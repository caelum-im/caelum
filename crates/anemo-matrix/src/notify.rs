//! Notifications from the account's push rules: the SDK evaluates them on
//! every synced event (decrypted where it can), so what notifies follows the
//! user's settings in any client. Each room's level is its push rule mode.

use std::collections::{HashMap, HashSet};

use anemo_core::{ConversationId, Notification, NotifyLevel};
use matrix_sdk::deserialized_responses::RawAnySyncOrStrippedTimelineEvent;
use matrix_sdk::notification_settings::{NotificationSettings, RoomNotificationMode};
use matrix_sdk::ruma::events::room::member::MembershipState;
use matrix_sdk::ruma::events::room::message::Relation;
use matrix_sdk::ruma::events::{
    AnyStrippedStateEvent, AnySyncMessageLikeEvent, AnySyncTimelineEvent,
};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedRoomId, RoomId, UserId};
use matrix_sdk::{Room, RoomState};

use crate::convert;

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
            let inviter = member_name(room, &member.sender).await;
            let title = room_name(room).unwrap_or_else(|| inviter.clone());
            Some(
                Notification::new(id, title, None, &format!("{inviter} invited you"), mention)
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
    let sender = member_name(room, event.sender()).await;
    let direct = room.direct_targets_length() > 0;
    let title = room_name(room).unwrap_or_else(|| sender.clone());
    let mut notification = Notification::new(
        ConversationId(room.room_id().to_string()),
        title,
        (!direct).then_some(sender),
        &text,
        mention,
    );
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

async fn member_name(room: &Room, user: &UserId) -> String {
    match room.get_member_no_sync(user).await {
        Ok(Some(member)) => member.name().to_owned(),
        _ => user.localpart().to_owned(),
    }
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
