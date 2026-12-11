//! Mapping from matrix-sdk types to the Conflux model.

use std::sync::Arc;

use conflux_core::{
    Conversation, ConversationKind, Message, MessageKind, MessageState, Reaction, ReplyPreview,
};
use matrix_sdk::Room;
use matrix_sdk::ruma::events::room::message::MessageType;
use matrix_sdk::ruma::{OwnedEventId, UserId};
use matrix_sdk_ui::timeline::{
    EventSendState, EventTimelineItem, MsgLikeKind, Profile, TimelineDetails, TimelineItem,
    TimelineItemContent,
};

pub fn conversation(room: &Room) -> Conversation {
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
    let (kind, body, edited) = content(event.content())?;
    Some(Message {
        id: item.unique_id().0.clone(),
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
    })
}

fn reply_preview(event: &EventTimelineItem) -> Option<ReplyPreview> {
    let details = event.content().in_reply_to()?;
    Some(match &details.event {
        TimelineDetails::Ready(original) => ReplyPreview {
            sender_name: sender_name(&original.sender, &original.sender_profile),
            body: content(&original.content)
                .map(|(_, body, _)| body)
                .unwrap_or_else(|| "Message".to_owned()),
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

fn content(content: &TimelineItemContent) -> Option<(MessageKind, String, bool)> {
    let TimelineItemContent::MsgLike(msg_like) = content else {
        return None;
    };
    Some(match &msg_like.kind {
        MsgLikeKind::Message(message) => {
            let (kind, body) = message_type(message.msgtype());
            (kind, body, message.is_edited())
        }
        MsgLikeKind::Redacted => (MessageKind::Redacted, "Message deleted".to_owned(), false),
        MsgLikeKind::UnableToDecrypt(_) => (
            MessageKind::Undecryptable,
            "Unable to decrypt this message yet".to_owned(),
            false,
        ),
        MsgLikeKind::Sticker(_) => (MessageKind::Unsupported, "Sticker".to_owned(), false),
        MsgLikeKind::Poll(_) => (MessageKind::Unsupported, "Poll".to_owned(), false),
        _ => (
            MessageKind::Unsupported,
            "Unsupported message".to_owned(),
            false,
        ),
    })
}

pub fn message_type(msgtype: &MessageType) -> (MessageKind, String) {
    match msgtype {
        MessageType::Text(t) => (MessageKind::Text, t.body.clone()),
        MessageType::Notice(n) => (MessageKind::Notice, n.body.clone()),
        MessageType::Emote(e) => (MessageKind::Emote, e.body.clone()),
        MessageType::Image(i) => (MessageKind::Unsupported, format!("Image: {}", i.body)),
        MessageType::Video(v) => (MessageKind::Unsupported, format!("Video: {}", v.body)),
        MessageType::Audio(a) => (MessageKind::Unsupported, format!("Audio: {}", a.body)),
        MessageType::File(f) => (MessageKind::Unsupported, format!("File: {}", f.body)),
        MessageType::Location(l) => (MessageKind::Unsupported, format!("Location: {}", l.body)),
        other => (MessageKind::Unsupported, other.body().to_owned()),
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
        let (kind, body) =
            message_type(&MessageType::Text(TextMessageEventContent::plain("hello")));
        assert_eq!((kind, body.as_str()), (MessageKind::Text, "hello"));
        let (kind, _) = message_type(&MessageType::Notice(NoticeMessageEventContent::plain(
            "bot",
        )));
        assert_eq!(kind, MessageKind::Notice);
        let (kind, body) = message_type(&MessageType::Emote(EmoteMessageEventContent::plain(
            "waves",
        )));
        assert_eq!((kind, body.as_str()), (MessageKind::Emote, "waves"));
    }
}
