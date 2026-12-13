//! Searching a room's messages, in the index the SDK keeps of the messages
//! this device loaded.
use conflux_core::{Message, MessageKind};
use matrix_sdk::Room;
use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation};
use matrix_sdk::ruma::events::{
    AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
};

/// The most results a search shows.
const LIMIT: usize = 50;

/// What the index is asked: the words of `query`, without the signs its
/// query language reads, which a person typing does not mean.
pub fn index_query(query: &str) -> String {
    query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The messages of `room` that match `query`, newest first, each with its
/// latest edit.
pub async fn search(room: &Room, query: &str, own: &UserId) -> anyhow::Result<Vec<Message>> {
    let query = index_query(query);
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let page = room.search(&query, LIMIT, None).await?;
    let cache = match room.client().event_cache() {
        Some(cache) => cache.room(room.room_id()).await.ok(),
        None => None,
    };
    let mut messages = Vec::with_capacity(page.events.len());
    for (_, event_id) in page.events {
        // Only what this device holds: the index has nothing else.
        let found = match &cache {
            Some((cache, _)) => cache
                .find_event_with_relations(&event_id, Some(vec![RelationType::Replacement]))
                .await
                .ok()
                .flatten(),
            None => None,
        };
        let Some((event, edits)) = found else {
            continue;
        };
        let latest = edits.iter().rev().find_map(|edit| new_content(edit.raw()));
        let Some(original) = original(event.raw()) else {
            continue;
        };
        let msgtype = latest.unwrap_or(original.content.msgtype);
        let (kind, body) = match &msgtype {
            MessageType::Emote(e) => (MessageKind::Emote, e.body.clone()),
            MessageType::Notice(n) => (MessageKind::Notice, n.body.clone()),
            other => (MessageKind::Text, other.body().to_owned()),
        };
        let sender_name = match room.get_member_no_sync(&original.sender).await {
            Ok(Some(member)) => member.name().to_owned(),
            _ => original.sender.localpart().to_owned(),
        };
        let mut message = Message::text(
            event_id.to_string(),
            original.sender.to_string(),
            body,
            i64::from(original.origin_server_ts.0),
        );
        message.sender_name = sender_name;
        message.own = original.sender == own;
        message.kind = kind;
        message.event_id = Some(event_id.to_string());
        message.edited = !edits.is_empty();
        messages.push(message);
    }
    Ok(messages)
}

fn original(
    raw: &matrix_sdk::ruma::serde::Raw<AnySyncTimelineEvent>,
) -> Option<matrix_sdk::ruma::events::room::message::OriginalSyncRoomMessageEvent> {
    match raw.deserialize().ok()? {
        AnySyncTimelineEvent::MessageLike(AnySyncMessageLikeEvent::RoomMessage(
            SyncMessageLikeEvent::Original(event),
        )) => Some(event),
        _ => None,
    }
}

/// The new text of an edit.
fn new_content(raw: &matrix_sdk::ruma::serde::Raw<AnySyncTimelineEvent>) -> Option<MessageType> {
    match original(raw)?.content.relates_to? {
        Relation::Replacement(replacement) => Some(replacement.new_content.msgtype),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_lose_the_index_syntax() {
        assert_eq!(
            index_query("Lunch: \"tomorrow\" OR NOT"),
            "lunch tomorrow or not"
        );
        assert_eq!(index_query("  ++ "), "");
        assert_eq!(index_query("café-crème"), "café crème");
    }
}
