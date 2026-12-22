//! Notifications from the account's push rules: the SDK evaluates them on
//! every synced event (decrypted where it can), so what notifies follows the
//! user's settings in any client. Each room's level is its push rule mode.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anemo_core::{
    ConversationId, EventSink, Notification, NotificationQueue, NotifyDefaults, NotifyLevel,
};
use matrix_sdk::deserialized_responses::RawAnySyncOrStrippedTimelineEvent;
use matrix_sdk::notification_settings::{
    IsEncrypted, IsOneToOne, NotificationSettings, RoomNotificationMode,
};
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::room::message::Relation;
use matrix_sdk::ruma::events::{
    AnyStrippedStateEvent, AnySyncMessageLikeEvent, AnySyncTimelineEvent,
};
use matrix_sdk::ruma::push::{PredefinedOverrideRuleId, RuleKind};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId, RoomId, UserId};
use matrix_sdk::{Client, Room, RoomState};

use crate::{convert, media};

/// Events older than this before the session started notify no one: they
/// were sent while the app was closed, and their rooms show them as unread.
const CATCH_UP_GRACE_MS: i64 = 60_000;

/// The level a room's push rule mode stands for; no mode of its own is the
/// default.
pub fn level(mode: Option<RoomNotificationMode>) -> NotifyLevel {
    match mode {
        None => NotifyLevel::Default,
        Some(RoomNotificationMode::AllMessages) => NotifyLevel::All,
        Some(RoomNotificationMode::MentionsAndKeywordsOnly) => NotifyLevel::Mentions,
        Some(RoomNotificationMode::Mute) => NotifyLevel::Off,
    }
}

/// The push rule mode for a level; `None` removes the room's own rules.
pub fn mode(level: NotifyLevel) -> Option<RoomNotificationMode> {
    match level {
        NotifyLevel::Default => None,
        NotifyLevel::All => Some(RoomNotificationMode::AllMessages),
        NotifyLevel::Mentions => Some(RoomNotificationMode::MentionsAndKeywordsOnly),
        NotifyLevel::Off => Some(RoomNotificationMode::Mute),
    }
}

/// The level of each room, from the push rules.
pub async fn levels(
    settings: &NotificationSettings,
    rooms: &[OwnedRoomId],
) -> HashMap<OwnedRoomId, NotifyLevel> {
    let mut levels = HashMap::new();
    for room in rooms {
        let mode = settings.get_user_defined_room_notification_mode(room).await;
        levels.insert(room.clone(), level(mode));
    }
    levels
}

/// Sets a room's level in the push rules.
pub async fn set_level(
    settings: &NotificationSettings,
    room: &RoomId,
    level: NotifyLevel,
) -> anyhow::Result<()> {
    match mode(level) {
        Some(mode) => settings.set_room_notification_mode(room, mode).await?,
        None => settings.delete_user_defined_room_rules(room).await?,
    }
    Ok(())
}

/// What notifies in rooms without a level of their own, and the keywords.
pub async fn defaults(settings: &NotificationSettings) -> NotifyDefaults {
    let mut levels = [None; 2];
    for (level, one_to_one) in levels.iter_mut().zip([IsOneToOne::Yes, IsOneToOne::No]) {
        let [plain, encrypted] = [IsEncrypted::No, IsEncrypted::Yes]
            .map(|encrypted| settings.get_default_room_notification_mode(encrypted, one_to_one));
        let (plain, encrypted) = (plain.await, encrypted.await);
        // The rules a room falls back to either notify or do not: a mention
        // has rules of its own.
        *level = (plain == encrypted).then_some(match plain {
            RoomNotificationMode::AllMessages => NotifyLevel::All,
            _ => NotifyLevel::Mentions,
        });
    }
    let mut keywords: Vec<String> = settings.enabled_keywords().await.into_iter().collect();
    keywords.sort_by_key(|k| k.to_lowercase());
    NotifyDefaults {
        direct: levels[0],
        groups: levels[1],
        keywords,
        all_off: settings
            .is_push_rule_enabled(RuleKind::Override, PredefinedOverrideRuleId::Master)
            .await
            .unwrap_or(false),
    }
}

/// Has nothing notify the user, or what the other rules say again.
pub async fn set_all_off(settings: &NotificationSettings, off: bool) -> anyhow::Result<()> {
    settings
        .set_push_rule_enabled(RuleKind::Override, PredefinedOverrideRuleId::Master, off)
        .await?;
    Ok(())
}

/// Sets what notifies in rooms without a level of their own, encrypted or
/// not: the push rules tell those apart, which means nothing to people.
pub async fn set_default(
    settings: &NotificationSettings,
    direct: bool,
    level: NotifyLevel,
) -> anyhow::Result<()> {
    let one_to_one = if direct {
        IsOneToOne::Yes
    } else {
        IsOneToOne::No
    };
    let mode = match level {
        NotifyLevel::All => RoomNotificationMode::AllMessages,
        _ => RoomNotificationMode::MentionsAndKeywordsOnly,
    };
    for encrypted in [IsEncrypted::No, IsEncrypted::Yes] {
        let set = settings
            .set_default_room_notification_mode(encrypted, one_to_one, mode)
            .await;
        // After the rule for messages the SDK sets one for polls, which not
        // every server has.
        let now = settings.get_default_room_notification_mode(encrypted, one_to_one);
        match set {
            Err(e) if now.await == mode => log::debug!("setting a push rule: {e}"),
            set => set?,
        }
    }
    Ok(())
}

/// Has a word notify the user, or no longer.
pub async fn set_keyword(
    settings: &NotificationSettings,
    keyword: &str,
    on: bool,
) -> anyhow::Result<()> {
    if on {
        settings.add_keyword(keyword.to_owned()).await?;
    } else {
        settings.remove_keyword(keyword).await?;
    }
    Ok(())
}

/// How many pictures of notifications download at once.
const PICTURE_FETCHES: usize = 4;

/// Sends the account's notifications, each with its picture.
#[derive(Clone)]
pub struct Notifier {
    queue: NotificationQueue,
    fetches: Arc<tokio::sync::Semaphore>,
}

impl Notifier {
    pub fn start(events: EventSink) -> Self {
        Self {
            queue: NotificationQueue::start(events),
            fetches: Arc::new(tokio::sync::Semaphore::new(PICTURE_FETCHES)),
        }
    }

    /// Sends a notification once its picture is there, without holding up
    /// the caller. (The notifier keeps no client, as the client's own
    /// handlers keep the notifier.)
    pub fn send(&self, client: &Client, notification: Notification) {
        let request = notification
            .avatar
            .as_deref()
            .and_then(convert::avatar_request);
        let picture = request.map(|request| {
            let (mut tx, picture) = tokio::sync::oneshot::channel();
            let (client, fetches) = (client.clone(), self.fetches.clone());
            anemo_core::rt::spawn(async move {
                let fetch = async {
                    let _permit = fetches.acquire().await;
                    media::content(&client, &request, None).await
                };
                tokio::select! {
                    content = fetch => match content {
                        Ok(bytes) => {
                            let _ = tx.send(bytes);
                        }
                        Err(e) => log::debug!("a notification's picture: {e}"),
                    },
                    // The notification went without it.
                    _ = tx.closed() => {}
                }
            });
            picture
        });
        self.queue.send(notification, picture);
    }
}

/// Whether the server knows which threads the user follows. The SDK decides
/// what notifies from the sync without that, so then replies in threads are
/// left to [`thread_replies`].
pub async fn follows_threads(client: &Client) -> bool {
    client.enabled_thread_subscriptions().await.unwrap_or(false)
}

/// What the user should be told about new replies in threads of a room: the
/// push rules tell threads the user follows from others.
pub async fn thread_replies(
    room: &Room,
    replies: &[Raw<AnySyncTimelineEvent>],
    own: &UserId,
    started_ms: i64,
) -> Vec<(OwnedEventId, Notification)> {
    let mut described = Vec::new();
    for raw in replies {
        let actions = match room.event_push_actions(raw).await {
            Ok(actions) => actions.unwrap_or_default(),
            Err(e) => {
                log::warn!("push rules for a reply in a thread: {e}");
                continue;
            }
        };
        if !actions.iter().any(|a| a.should_notify()) {
            continue;
        }
        let mention = actions.iter().any(|a| a.is_highlight());
        let since = started_ms - CATCH_UP_GRACE_MS;
        if let Some(id) = raw.get_field("event_id").ok().flatten()
            && let Some(notification) = describe_event(raw, mention, room, own, since).await
        {
            described.push((id, notification));
        }
    }
    described
}

/// What the user should be told about an event the push rules say notifies.
/// `None` for the user's own events, edits, events from before the session
/// started, invitations known before it, and kinds of event with nothing
/// worth saying.
pub async fn describe(
    notification: &matrix_sdk::sync::Notification,
    room: &Room,
    own: &UserId,
    started_ms: i64,
    known_invites: &HashSet<OwnedRoomId>,
) -> Option<Notification> {
    let mention = notification.actions.iter().any(|a| a.is_highlight());
    let id = ConversationId(room.room_id().to_string());
    match &notification.event {
        RawAnySyncOrStrippedTimelineEvent::Sync(raw) => {
            describe_event(raw, mention, room, own, started_ms - CATCH_UP_GRACE_MS).await
        }
        RawAnySyncOrStrippedTimelineEvent::Stripped(raw) => {
            let AnyStrippedStateEvent::RoomMember(member) = raw.deserialize().ok()? else {
                return None;
            };
            if member.content.membership != MembershipState::Invite
                || member.state_key != own
                || room.state() != RoomState::Invited
                || known_invites.contains(room.room_id())
            {
                return None;
            }
            let (inviter, avatar) = member_profile(room, &member.sender).await;
            let title = room_name(room).unwrap_or_else(|| inviter.clone());
            Some(
                Notification::new(id, title, None, &format!("{inviter} invited you"), mention)
                    .with_avatar(avatar)
                    .open_only(),
            )
        }
    }
}

/// What the user should be told about a room event that notifies, `mention`
/// if it mentions them: `None` for their own events, edits, events sent
/// before `since_ms`, and kinds of event with nothing worth saying.
pub async fn describe_event(
    raw: &Raw<AnySyncTimelineEvent>,
    mention: bool,
    room: &Room,
    own: &UserId,
    since_ms: i64,
) -> Option<Notification> {
    let event = raw.deserialize().ok()?;
    if event.sender() == own || i64::from(event.origin_server_ts().0) < since_ms {
        return None;
    }
    let text = event_text(&event)?;
    let (sender, avatar) = member_profile(room, event.sender()).await;
    let direct = room.direct_targets_length() > 0;
    let title = room_name(room).unwrap_or_else(|| sender.clone());
    let mut notification = Notification::new(
        ConversationId(room.room_id().to_string()),
        title,
        (!direct).then_some(sender),
        &text,
        mention,
    )
    .with_avatar(avatar);
    notification.thread =
        matrix_sdk_common::serde_helpers::extract_thread_root(raw).map(|id| id.to_string());
    Some(notification)
}

/// What a notifying event says, or `None` to stay quiet about it.
fn event_text(event: &AnySyncTimelineEvent) -> Option<String> {
    let AnySyncTimelineEvent::MessageLike(event) = event else {
        return None;
    };
    Some(match event {
        AnySyncMessageLikeEvent::RoomMessage(message) => {
            let message = message.as_original()?;
            // An edit already notified as the message it changes.
            if matches!(message.content.relates_to, Some(Relation::Replacement(_))) {
                return None;
            }
            let msgtype = &message.content.msgtype;
            let (_, body, attachment) = convert::message_type(msgtype);
            let body = convert::open_text(body, convert::rich(msgtype));
            match attachment {
                Some(attachment) if body.is_empty() => attachment.summary(),
                _ => body,
            }
        }
        AnySyncMessageLikeEvent::RoomEncrypted(_) => "Encrypted message".to_owned(),
        AnySyncMessageLikeEvent::Sticker(_) => "Sticker".to_owned(),
        AnySyncMessageLikeEvent::CallInvite(_) => "Calling".to_owned(),
        AnySyncMessageLikeEvent::PollStart(_) | AnySyncMessageLikeEvent::UnstablePollStart(_) => {
            "Poll".to_owned()
        }
        _ => return None,
    })
}

/// A member's name and picture: the room's where they have none.
async fn member_profile(room: &Room, user: &UserId) -> (String, Option<String>) {
    let (name, avatar) = match room.get_member_no_sync(user).await {
        Ok(Some(member)) => (
            member.name().to_owned(),
            member.avatar_url().map(ToString::to_string),
        ),
        _ => (user.localpart().to_owned(), None),
    };
    let avatar = avatar.or_else(|| room.avatar_url().map(|url| url.to_string()));
    (name, avatar)
}

fn room_name(room: &Room) -> Option<String> {
    room.cached_display_name()
        .map(|n| n.to_string())
        .or_else(|| room.name())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_and_modes_map_both_ways() {
        for level in [
            NotifyLevel::Default,
            NotifyLevel::All,
            NotifyLevel::Mentions,
            NotifyLevel::Off,
        ] {
            assert_eq!(super::level(mode(level)), level);
        }
    }
}
