//! Mapping from matrix-sdk types to the Conflux model.

use std::sync::Arc;

use conflux_core::{
    Attachment, AttachmentKind, Conversation, ConversationKind, IdentityTrust, Invite, Message,
    MessageKind, MessageState, PeerIdentity, Reaction, ReplyPreview, ThreadSummary, WAVEFORM_MAX,
};
use matrix_sdk::encryption::identities::UserIdentity;
use matrix_sdk::media::{MediaFormat, MediaRequestParameters, MediaThumbnailSettings};
use matrix_sdk::ruma::events::room::MediaSource;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::{OwnedEventId, OwnedUserId, UInt, UserId};
use matrix_sdk::{Room, RoomState};
use matrix_sdk_ui::timeline::{
    EmbeddedEvent, EventSendState, EventTimelineItem, MsgLikeKind, Profile, TimelineDetails,
    TimelineItem, TimelineItemContent,
};

/// What an invitation says, read once from the store.
#[derive(Clone, Debug, Default)]
pub struct InviteInfo {
    pub inviter: Option<String>,
    pub inviter_address: Option<String>,
    /// The inviter marked it a direct chat.
    pub direct: bool,
}

impl InviteInfo {
    pub async fn of(room: &Room) -> Self {
        let (inviter, inviter_address) = match room.invite_details().await {
            Ok(invite) => (
                Some(
                    invite
                        .inviter
                        .map(|member| member.name().to_owned())
                        .unwrap_or_else(|| invite.inviter_id.to_string()),
                ),
                Some(invite.inviter_id.to_string()),
            ),
            Err(e) => {
                log::warn!("invitation to {}: {e}", room.room_id());
                (None, None)
            }
        };
        let direct = room.is_direct().await.unwrap_or(false);
        Self {
            inviter,
            inviter_address,
            direct,
        }
    }
}

/// The other person of a direct chat with exactly one.
pub fn direct_peer(room: &Room) -> Option<OwnedUserId> {
    let targets = room.direct_targets();
    let mut users = targets.iter().filter_map(|t| t.as_user_id());
    match (users.next(), users.next()) {
        (Some(user), None) => Some(user.to_owned()),
        _ => None,
    }
}

/// How far the user trusts `identity`.
pub fn identity_trust(identity: &UserIdentity) -> IdentityTrust {
    if identity.is_verified() {
        IdentityTrust::Verified
    } else if identity.has_verification_violation() {
        IdentityTrust::Changed
    } else {
        IdentityTrust::Unverified
    }
}

/// A room as a conversation. `invite` says what its invitation says, for a
/// room the user is invited to; `peer` is the other person of a direct chat
/// with their trust, when they have an identity.
pub fn conversation(
    room: &Room,
    invite: Option<&InviteInfo>,
    peer: Option<(&UserId, IdentityTrust)>,
) -> Conversation {
    let name = room
        .cached_display_name()
        .map(|n| n.to_string())
        .or_else(|| room.name())
        .unwrap_or_else(|| room.room_id().to_string());
    let kind = if room.direct_targets_length() > 0 {
        ConversationKind::Direct
    } else {
        ConversationKind::Group
    };
    let mut c = Conversation::new(room.room_id().to_string(), name, kind);
    c.unread = room.num_unread_messages();
    c.last_activity_ms = room.latest_event_timestamp().map(|ts| i64::from(ts.0));
    c.encrypted = room.encryption_state().is_encrypted();
    c.peer = peer.map(|(user, trust)| PeerIdentity {
        user_id: user.to_string(),
        trust,
    });
    if room.state() == RoomState::Invited {
        let invite = invite.cloned().unwrap_or_default();
        if invite.direct {
            c.kind = ConversationKind::Direct;
        }
        c.invite = Some(Invite {
            inviter: invite.inviter,
            inviter_address: invite.inviter_address,
        });
    }
    c
}

/// Converts a timeline to messages. An own message counts as read once
/// another member's read receipt points at it or at a later event.
pub fn messages(items: &[Arc<TimelineItem>], own: &UserId) -> Vec<Message> {
    let mut messages = Vec::new();
    let mut read_up_to = None;
    for item in items {
        let Some(event) = item.as_event() else {
            continue;
        };
        if let Some(message) = message(item, own) {
            messages.push(message);
        }
        if !messages.is_empty() && event.read_receipts().keys().any(|user| user != own) {
            read_up_to = Some(messages.len() - 1);
        }
    }
    if let Some(last) = read_up_to {
        for message in &mut messages[..=last] {
            if message.own && message.state == MessageState::Sent {
                message.state = MessageState::Read;
            }
        }
    }
    messages
}

/// Converts a timeline item to a message, or `None` for items Conflux does
/// not show (date dividers, read markers, state events).
pub fn message(item: &TimelineItem, own: &UserId) -> Option<Message> {
    let event = item.as_event()?;
    let (kind, body, edited, attachment) = content(event.content())?;
    Some(Message {
        id: item.unique_id().0.clone(),
        event_id: event.event_id().map(ToString::to_string),
        sender_id: event.sender().to_string(),
        sender_name: sender_name(event.sender(), event.sender_profile()),
        body,
        timestamp_ms: i64::from(event.timestamp().0),
        own: event.is_own(),
        state: send_state(event),
        kind,
        encrypted: event.encryption_info().is_some() || kind == MessageKind::Undecryptable,
        edited,
        reactions: event
            .reactions()
            .iter()
            .map(|(key, senders)| Reaction {
                key: key.clone(),
                count: senders.len(),
                own: senders.contains_key(own),
            })
            .collect(),
        reply_to: reply_preview(event),
        attachment,
        thread: thread_summary(event),
    })
}

/// One line for a message quoted in another: its text, or what it sends.
fn quoted(event: &EmbeddedEvent) -> String {
    content(&event.content)
        .map(|(_, body, _, attachment)| match attachment {
            Some(a) if body.is_empty() => a.summary(),
            _ => body,
        })
        .unwrap_or_else(|| "Message".to_owned())
}

fn reply_preview(event: &EventTimelineItem) -> Option<ReplyPreview> {
    let details = event.content().in_reply_to()?;
    Some(match &details.event {
        TimelineDetails::Ready(original) => ReplyPreview {
            sender_name: sender_name(&original.sender, &original.sender_profile),
            body: quoted(original),
        },
        TimelineDetails::Error(_) => ReplyPreview {
            sender_name: String::new(),
            body: "The original message is not available".to_owned(),
        },
        TimelineDetails::Unavailable | TimelineDetails::Pending => ReplyPreview {
            sender_name: String::new(),
            body: "Loading…".to_owned(),
        },
    })
}

/// The thread a message starts, unless every reply in it was deleted.
fn thread_summary(event: &EventTimelineItem) -> Option<ThreadSummary> {
    let summary = event.content().thread_summary()?;
    if summary.num_replies == 0 {
        return None;
    }
    let latest = match &summary.latest_event {
        TimelineDetails::Ready(latest) => Some((
            sender_name(&latest.sender, &latest.sender_profile),
            quoted(latest),
        )),
        _ => None,
    };
    Some(ThreadSummary {
        replies: summary.num_replies,
        latest,
    })
}

/// Replies whose original message is not loaded, by the reply's event id,
/// for `Timeline::fetch_details_for_event`.
pub fn missing_replies(items: &[Arc<TimelineItem>]) -> Vec<OwnedEventId> {
    items
        .iter()
        .filter_map(|item| item.as_event())
        .filter(|event| {
            event
                .content()
                .in_reply_to()
                .is_some_and(|details| matches!(details.event, TimelineDetails::Unavailable))
        })
        .filter_map(|event| event.event_id().map(ToOwned::to_owned))
        .collect()
}

fn sender_name(sender: &UserId, profile: &TimelineDetails<Profile>) -> String {
    match profile {
        TimelineDetails::Ready(profile) => profile
            .display_name
            .clone()
            .unwrap_or_else(|| sender.to_string()),
        _ => sender.to_string(),
    }
}

fn send_state(event: &EventTimelineItem) -> MessageState {
    match event.send_state() {
        None | Some(EventSendState::Sent { .. }) => MessageState::Sent,
        Some(EventSendState::NotSentYet { .. }) => MessageState::Sending,
        Some(EventSendState::SendingFailed { .. }) => MessageState::Failed,
    }
}

type Content = (MessageKind, String, bool, Option<Attachment>);

fn content(content: &TimelineItemContent) -> Option<Content> {
    let TimelineItemContent::MsgLike(msg_like) = content else {
        return None;
    };
    Some(match &msg_like.kind {
        MsgLikeKind::Message(message) => {
            let (kind, body, attachment) = message_type(message.msgtype());
            (kind, body, message.is_edited(), attachment)
        }
        MsgLikeKind::Redacted => (
            MessageKind::Redacted,
            "Message deleted".to_owned(),
            false,
            None,
        ),
        MsgLikeKind::UnableToDecrypt(_) => (
            MessageKind::Undecryptable,
            "Unable to decrypt this message yet".to_owned(),
            false,
            None,
        ),
        MsgLikeKind::Sticker(_) => (MessageKind::Unsupported, "Sticker".to_owned(), false, None),
        MsgLikeKind::Poll(_) => (MessageKind::Unsupported, "Poll".to_owned(), false, None),
        _ => (
            MessageKind::Unsupported,
            "Unsupported message".to_owned(),
            false,
            None,
        ),
    })
}

/// The kind and text of a message, and its attachment. A media message's
/// text is its caption: empty when the body is only the file name.
pub fn message_type(msgtype: &MessageType) -> (MessageKind, String, Option<Attachment>) {
    let media = |kind, filename: &str, caption: Option<&str>, mime, size, dimensions| {
        (
            MessageKind::Text,
            caption.unwrap_or_default().to_owned(),
            Some(Attachment {
                kind,
                name: filename.to_owned(),
                mime,
                size,
                dimensions,
                ..Default::default()
            }),
        )
    };
    let ms = |d: std::time::Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let uint = |n: Option<UInt>| n.map(u64::from);
    let pixels =
        |w: Option<UInt>, h: Option<UInt>| Some((u32::try_from(w?).ok()?, u32::try_from(h?).ok()?));
    match msgtype {
        MessageType::Text(t) => (MessageKind::Text, t.body.clone(), None),
        MessageType::Notice(n) => (MessageKind::Notice, n.body.clone(), None),
        MessageType::Emote(e) => (MessageKind::Emote, e.body.clone(), None),
        MessageType::Image(i) => {
            let info = i.info.as_deref();
            media(
                AttachmentKind::Image,
                i.filename(),
                i.caption(),
                info.and_then(|i| i.mimetype.clone()),
                uint(info.and_then(|i| i.size)),
                info.and_then(|i| pixels(i.width, i.height)),
            )
        }
        MessageType::Video(v) => {
            let info = v.info.as_deref();
            let mut video = media(
                AttachmentKind::Video,
                v.filename(),
                v.caption(),
                info.and_then(|i| i.mimetype.clone()),
                uint(info.and_then(|i| i.size)),
                info.and_then(|i| pixels(i.width, i.height)),
            );
            if let Some(attachment) = &mut video.2 {
                attachment.duration_ms = info.and_then(|i| i.duration).map(ms);
            }
            video
        }
        MessageType::Audio(a) => {
            let info = a.info.as_deref();
            let mut audio = media(
                AttachmentKind::Audio,
                a.filename(),
                a.caption(),
                info.and_then(|i| i.mimetype.clone()),
                uint(info.and_then(|i| i.size)),
                None,
            );
            if let Some(attachment) = &mut audio.2 {
                // Element puts the duration and waveform of voice messages
                // in MSC1767's audio block, others in the info.
                attachment.duration_ms = a
                    .audio
                    .as_ref()
                    .map(|details| details.duration)
                    .or(info.and_then(|i| i.duration))
                    .map(ms);
                attachment.waveform = a
                    .audio
                    .as_ref()
                    .map(|details| {
                        details
                            .waveform
                            .iter()
                            .map(|v| u16::try_from(v.get()).unwrap_or(u16::MAX).min(WAVEFORM_MAX))
                            .collect()
                    })
                    .unwrap_or_default();
                attachment.voice = a.voice.is_some();
            }
            audio
        }
        MessageType::File(f) => {
            let info = f.info.as_deref();
            media(
                AttachmentKind::File,
                f.filename(),
                f.caption(),
                info.and_then(|i| i.mimetype.clone()),
                uint(info.and_then(|i| i.size)),
                None,
            )
        }
        MessageType::Location(l) => (
            MessageKind::Unsupported,
            format!("Location: {}", l.body),
            None,
        ),
        // Its body is a fallback saying the client cannot verify in chats.
        MessageType::VerificationRequest(_) => (
            MessageKind::Notice,
            "Asked to verify each other.".to_owned(),
            None,
        ),
        other => (MessageKind::Unsupported, other.body().to_owned(), None),
    }
}

/// Longest side of the thumbnails Conflux asks the server for.
const THUMBNAIL_SIZE: u32 = 800;

/// How to download a media message's file, or a thumbnail of an image.
/// Encrypted images have no server thumbnails, so without one from the
/// sender the whole file is fetched.
pub fn media_request(msgtype: &MessageType, thumbnail: bool) -> Option<MediaRequestParameters> {
    let (source, sender_thumbnail, image) = match msgtype {
        MessageType::Image(i) => (
            &i.source,
            i.info.as_ref().and_then(|i| i.thumbnail_source.clone()),
            true,
        ),
        MessageType::Video(v) => (
            &v.source,
            v.info.as_ref().and_then(|i| i.thumbnail_source.clone()),
            false,
        ),
        MessageType::Audio(a) => (&a.source, None, false),
        MessageType::File(f) => (
            &f.source,
            f.info.as_ref().and_then(|i| i.thumbnail_source.clone()),
            false,
        ),
        _ => return None,
    };
    let file = |source: MediaSource| MediaRequestParameters {
        source,
        format: MediaFormat::File,
    };
    if !thumbnail {
        return Some(file(source.clone()));
    }
    if let Some(sender_thumbnail) = sender_thumbnail {
        return Some(file(sender_thumbnail));
    }
    if !image {
        return None;
    }
    Some(match source {
        MediaSource::Plain(_) => MediaRequestParameters {
            source: source.clone(),
            format: MediaFormat::Thumbnail(MediaThumbnailSettings::new(
                THUMBNAIL_SIZE.into(),
                THUMBNAIL_SIZE.into(),
            )),
        },
        MediaSource::Encrypted(_) => file(source.clone()),
    })
}

pub fn thread_entry(
    item: &matrix_sdk_ui::timeline::thread_list_service::ThreadListItem,
) -> conflux_core::ThreadEntry {
    use matrix_sdk_ui::timeline::thread_list_service::ThreadListItemEvent;
    let describe = |event: &ThreadListItemEvent| {
        let body = event
            .content
            .as_ref()
            .and_then(content)
            .map(|(_, body, _, attachment)| match attachment {
                Some(a) if body.is_empty() => a.summary(),
                _ => body,
            })
            .unwrap_or_else(|| "Message".to_owned());
        (sender_name(&event.sender, &event.sender_profile), body)
    };
    let (sender, body) = describe(&item.root_event);
    conflux_core::ThreadEntry {
        root: item.root_event.event_id.to_string(),
        sender,
        body,
        summary: ThreadSummary {
            replies: item.num_replies,
            latest: item.latest_event.as_ref().map(describe),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::events::room::message::{
        EmoteMessageEventContent, NoticeMessageEventContent, TextMessageEventContent,
    };

    #[test]
    fn text_types_map_to_kinds() {
        let (kind, body, _) =
            message_type(&MessageType::Text(TextMessageEventContent::plain("hello")));
        assert_eq!((kind, body.as_str()), (MessageKind::Text, "hello"));
        let (kind, _, _) = message_type(&MessageType::Notice(NoticeMessageEventContent::plain(
            "bot",
        )));
        assert_eq!(kind, MessageKind::Notice);
        let (kind, body, _) = message_type(&MessageType::Emote(EmoteMessageEventContent::plain(
            "waves",
        )));
        assert_eq!((kind, body.as_str()), (MessageKind::Emote, "waves"));
    }
}
