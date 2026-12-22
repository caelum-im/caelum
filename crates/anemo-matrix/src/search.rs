//! Searching a room's messages, in the index the SDK keeps of the messages
//! this device loaded, and loading the last months of every room into it.
use anemo_core::{Message, MessageKind};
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

/// How far the messages in the index go back.
#[cfg_attr(target_family = "wasm", expect(dead_code, reason = "no index there"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Only what this device happened to load: the browser, which has no
    /// index.
    #[default]
    Loaded,
    /// The last months are being loaded.
    Filling,
    /// The last months have been loaded, except in very busy rooms.
    Months,
}

impl Reach {
    /// What a search says about how far it went.
    pub fn note(self) -> &'static str {
        match self {
            Reach::Loaded => "Searched the messages this device has loaded.",
            Reach::Filling => {
                "Searched the messages this device has loaded. It is still loading those of the \
                 last three months."
            }
            Reach::Months => "Searched the messages of about the last three months.",
        }
    }
}

/// Loads the last three months of every joined room into the index, which
/// also survives in the store. Rooms go one after another, the ones active
/// last first, so other requests are not held up. Does so once a day:
/// `marker` is the file that says when it last did. Messages that arrive
/// meanwhile are indexed as they come.
#[cfg(not(target_family = "wasm"))]
pub(crate) async fn fill_index(
    client: matrix_sdk::Client,
    marker: std::path::PathBuf,
    reach: tokio::sync::watch::Sender<Reach>,
) {
    use matrix_sdk::event_cache::SearchBackfillStrategy;

    let now = anemo_core::now_ms();
    if filled_lately(anemo_core::fs::read(&marker).ok().as_deref(), now) {
        reach.send_replace(Reach::Months);
        return;
    }
    let Some(cache) = client.event_cache() else {
        return;
    };
    reach.send_replace(Reach::Filling);
    // After signing in, the rooms come in over several syncs.
    let mut rooms = 0;
    while rooms != client.joined_rooms().len() {
        rooms = client.joined_rooms().len();
        anemo_core::rt::time::sleep(ROOMS_SETTLE).await;
    }
    cache
        .run_search_backfill(SearchBackfillStrategy::Foreground)
        .await;
    reach.send_replace(Reach::Months);
    if let Err(e) = anemo_core::fs::write(&marker, now.to_string().as_bytes()) {
        log::warn!("could not note that the search index is filled: {e}");
    }
}

/// How long no more rooms come in before the index is filled.
#[cfg(not(target_family = "wasm"))]
const ROOMS_SETTLE: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether a marker with this content says the index was filled within a
/// day before `now_ms`.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
fn filled_lately(marker: Option<&[u8]>, now_ms: i64) -> bool {
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;
    marker
        .and_then(|bytes| std::str::from_utf8(bytes).ok()?.trim().parse::<i64>().ok())
        .is_some_and(|filled| (0..DAY_MS).contains(&(now_ms - filled)))
}

/// The messages of `room` that match `query`, newest first, each with its
/// latest edit.
pub async fn search(room: &Room, query: &str, own: &UserId) -> anyhow::Result<Vec<Message>> {
    let query = index_query(query);
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let cache = match room.client().event_cache() {
        Some(cache) => cache.room(room.room_id()).await.ok(),
        None => None,
    };
    let found = matching(room, cache.as_ref().map(|(cache, _)| cache), &query).await?;
    let mut messages = Vec::with_capacity(found.len());
    for event_id in found {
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
        message.formatted = crate::convert::rich(&msgtype);
        message.event_id = Some(event_id.to_string());
        message.edited = !edits.is_empty();
        messages.push(message);
    }
    Ok(messages)
}

/// The events the index finds for `query`, best first.
#[cfg(not(target_family = "wasm"))]
async fn matching(
    room: &Room,
    _cache: Option<&matrix_sdk::event_cache::RoomEventCache>,
    query: &str,
) -> anyhow::Result<Vec<matrix_sdk::ruma::OwnedEventId>> {
    let page = room.search(query, LIMIT, None).await?;
    Ok(page.events.into_iter().map(|(_, id)| id).collect())
}

/// The messages in memory whose text holds every word of `query`, newest
/// first. The browser has no search index: its loaded messages are
/// searched as they are.
#[cfg(target_family = "wasm")]
async fn matching(
    _room: &Room,
    cache: Option<&matrix_sdk::event_cache::RoomEventCache>,
    query: &str,
) -> anyhow::Result<Vec<matrix_sdk::ruma::OwnedEventId>> {
    use crate::error::SdkResult as _;
    let Some(cache) = cache else {
        return Ok(Vec::new());
    };
    let words: Vec<&str> = query.split(' ').collect();
    let events = cache.events().await.into_anyhow()?;
    Ok(events
        .iter()
        .rev()
        .filter_map(|event| {
            let original = original(event.raw())?;
            let body = original.content.msgtype.body().to_lowercase();
            words
                .iter()
                .all(|word| body.contains(word))
                .then_some(original.event_id)
        })
        .take(LIMIT)
        .collect())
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
    fn the_index_is_filled_once_a_day() {
        let day = 24 * 60 * 60 * 1000;
        assert!(!filled_lately(None, day));
        assert!(!filled_lately(Some(b"nonsense"), day));
        assert!(filled_lately(Some(b"1000"), 2000));
        assert!(!filled_lately(Some(b"1000"), 1000 + day));
        // The clock was set back.
        assert!(!filled_lately(Some(b"3000"), 2000));
    }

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
