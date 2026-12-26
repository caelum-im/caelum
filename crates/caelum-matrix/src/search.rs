// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Searching a room's messages: in the index the SDK keeps of the messages
//! this device loaded, or in the browser, which has none, in the messages it
//! saved; loading the last months of every room for that; and going on
//! through a room's older history.
use std::collections::HashSet;
use std::time::Duration;

use caelum_core::{Message, MessageKind};
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::event_cache::RoomEventCache;
use matrix_sdk::ruma::events::relation::RelationType;
use matrix_sdk::ruma::events::room::message::{MessageType, Relation};
use matrix_sdk::ruma::events::{
    AnySyncMessageLikeEvent, AnySyncTimelineEvent, SyncMessageLikeEvent,
};
use matrix_sdk::ruma::{EventId, OwnedEventId, UserId};

use crate::error::SdkResult as _;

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

/// How far the messages searched go back.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Only what this device happened to load.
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

/// Loads the last three months of every joined room into the store, and into
/// the index where there is one. Rooms go one after another, the ones active
/// last first, so other requests are not held up. Does so once a day:
/// `marker` is the file that says when it last did. Messages that arrive
/// meanwhile are indexed as they come.
pub(crate) async fn fill_index(
    client: matrix_sdk::Client,
    marker: std::path::PathBuf,
    reach: tokio::sync::watch::Sender<Reach>,
) {
    use matrix_sdk::event_cache::SearchBackfillStrategy;

    let now = caelum_core::now_ms();
    if filled_lately(caelum_core::fs::read(&marker).ok().as_deref(), now) {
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
        caelum_core::rt::time::sleep(ROOMS_SETTLE).await;
    }
    cache
        .run_search_backfill(SearchBackfillStrategy::Foreground)
        .await;
    reach.send_replace(Reach::Months);
    if let Err(e) = caelum_core::fs::write(&marker, now.to_string().as_bytes()) {
        log::warn!("could not note that the search index is filled: {e}");
    }
}

/// The file that says when [`fill_index`] last did, in the account's
/// directory. It goes with the stores natively. The browser keeps those
/// elsewhere, and no file in their folder.
pub(crate) fn marker(account_dir: &std::path::Path) -> std::path::PathBuf {
    if cfg!(target_family = "wasm") {
        account_dir.join("matrix-search-filled")
    } else {
        account_dir.join("matrix").join("search-filled")
    }
}

/// How long no more rooms come in before the index is filled.
const ROOMS_SETTLE: Duration = Duration::from_secs(5);

/// Whether a marker with this content says the index was filled within a
/// day before `now_ms`.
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
    let client = room.client();
    let Some(client_cache) = client.event_cache() else {
        return Ok(Vec::new());
    };
    let (cache, _tasks) = client_cache.room(room.room_id()).await.into_anyhow()?;
    let found = matching(room, &cache, &query).await?;
    let mut messages = Vec::with_capacity(found.len());
    for event_id in found {
        // Only what this device holds: the index has nothing else.
        if let Some(message) = describe(room, &cache, &event_id, own).await
            // The index knows of edits; the texts themselves do not.
            && (cfg!(not(target_family = "wasm")) || holds(&message.body, &query))
        {
            messages.push(message);
        }
    }
    Ok(messages)
}

/// The message with this id with its latest edit, where the device holds it.
async fn describe(
    room: &Room,
    cache: &RoomEventCache,
    event_id: &EventId,
    own: &UserId,
) -> Option<Message> {
    let (event, edits) = cache
        .find_event_with_relations(event_id, Some(vec![RelationType::Replacement]))
        .await
        .ok()
        .flatten()?;
    let original = original(event.raw())?;
    // Only a message's sender can edit it.
    let edits = edits
        .iter()
        .filter(|edit| edit.sender().as_ref() == Some(&original.sender))
        .collect::<Vec<_>>();
    let latest = edits.iter().rev().find_map(|edit| new_content(edit.raw()));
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
    Some(message)
}

/// How many events going on asks the server for at a time.
const PAGE: u16 = 100;

/// Going on stops once it found this many messages.
const ENOUGH: usize = 20;

/// How often keys for messages that could not be read are waited for, and
/// how long each time.
const KEY_WAITS: u32 = 4;
const KEY_WAIT: Duration = Duration::from_millis(750);

/// How going on with a search goes.
#[derive(Debug, Default)]
pub struct Progress {
    /// Matches found since the last time.
    pub messages: Vec<Message>,
    /// The time of the oldest message searched.
    pub back_to_ms: Option<i64>,
    /// The whole history has been searched.
    pub whole: bool,
}

/// Goes on with a search through the room's older history, loading it from
/// the server where the device does not hold it, until enough is found that
/// is not `known` or nothing is left. What it loads is kept for later
/// searches. Tells `report` after each page.
pub async fn further(
    room: &Room,
    query: &str,
    known: HashSet<String>,
    own: &UserId,
    mut report: impl FnMut(Progress),
) -> anyhow::Result<()> {
    let query = index_query(query);
    let client = room.client();
    let Some(client_cache) = client.event_cache() else {
        anyhow::bail!("messages are not kept here");
    };
    let (cache, _tasks) = client_cache.room(room.room_id()).await.into_anyhow()?;
    let mut looked = Looked {
        done: known
            .iter()
            .filter_map(|id| EventId::parse(id).ok())
            .collect(),
        ..Looked::default()
    };
    let mut found = 0;
    // What is in memory first, newest first, as pages come.
    let mut held = cache.events().await.into_anyhow()?;
    let mut page = newest(&mut held);
    let mut back_to_ms = None;
    let mut whole = false;
    loop {
        back_to_ms = page.iter().rev().find_map(time_of).or(back_to_ms);
        let messages = look(room, &cache, &query, own, &page, &mut looked).await;
        found += messages.len();
        report(Progress {
            messages,
            back_to_ms,
            whole,
        });
        if whole || found >= ENOUGH {
            break;
        }
        if !held.is_empty() {
            page = newest(&mut held);
            continue;
        }
        let outcome = cache
            .pagination()
            .run_backwards_once(PAGE)
            .await
            .into_anyhow()?;
        whole = outcome.reached_start;
        page = outcome.events;
    }
    // Asking for a page also asks the backup for the keys it lacks, which
    // come in a moment later.
    for _ in 0..KEY_WAITS {
        if looked.unread.is_empty() || found >= ENOUGH {
            break;
        }
        caelum_core::rt::time::sleep(KEY_WAIT).await;
        let mut page = cache.events().await.into_anyhow()?;
        page.reverse();
        let messages = look(room, &cache, &query, own, &page, &mut looked).await;
        found += messages.len();
        if !messages.is_empty() {
            report(Progress {
                messages,
                back_to_ms,
                whole,
            });
        }
    }
    Ok(())
}

/// Takes the newest page off `events`, which end with the newest, and turns
/// it around.
fn newest(events: &mut Vec<TimelineEvent>) -> Vec<TimelineEvent> {
    let mut page = events.split_off(events.len().saturating_sub(PAGE.into()));
    page.reverse();
    page
}

/// What going on with a search has been through.
#[derive(Default)]
struct Looked {
    /// The messages found or turned down.
    done: HashSet<OwnedEventId>,
    /// Messages whose edits match, which have not come yet.
    wanted: HashSet<OwnedEventId>,
    /// Events that could not be decrypted.
    unread: HashSet<OwnedEventId>,
}

/// The messages among `events` that match and were not looked at before.
async fn look(
    room: &Room,
    cache: &RoomEventCache,
    query: &str,
    own: &UserId,
    events: &[TimelineEvent],
    looked: &mut Looked,
) -> Vec<Message> {
    for event in events {
        if let Some(id) = event.event_id() {
            if event.kind.is_utd() {
                looked.unread.insert(id.to_owned());
            } else {
                looked.unread.remove(id);
            }
        }
    }
    let mut candidates = candidates(events, query, &looked.wanted);
    candidates.retain(|id| !looked.done.contains(id));
    let mut messages = Vec::new();
    for id in candidates {
        let Some(message) = describe(room, cache, &id, own).await else {
            looked.wanted.insert(id);
            continue;
        };
        looked.wanted.remove(&id);
        if holds(&message.body, query) {
            messages.push(message);
        }
        looked.done.insert(id);
    }
    messages
}

/// The messages that `events` say may match: those whose text does, those an
/// edit gives such a text, and `wanted` ones. In the order of `events`, each
/// once.
fn candidates(
    events: &[TimelineEvent],
    query: &str,
    wanted: &HashSet<OwnedEventId>,
) -> Vec<OwnedEventId> {
    let mut seen = HashSet::new();
    events
        .iter()
        .filter_map(|event| {
            let message = original(event.raw())?;
            match message.content.relates_to {
                Some(Relation::Replacement(edit)) => {
                    holds(edit.new_content.msgtype.body(), query).then_some(edit.event_id)
                }
                _ => (wanted.contains(&message.event_id)
                    || holds(message.content.msgtype.body(), query))
                .then_some(message.event_id),
            }
        })
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

/// Whether `text` holds every word of `query`, one of [`index_query`]'s.
fn holds(text: &str, query: &str) -> bool {
    caelum_core::matches_query(text, query)
}

fn time_of(event: &TimelineEvent) -> Option<i64> {
    Some(i64::from(event.timestamp()?.0))
}

/// The events the index finds for `query`, best first.
#[cfg(not(target_family = "wasm"))]
async fn matching(
    room: &Room,
    _cache: &RoomEventCache,
    query: &str,
) -> anyhow::Result<Vec<OwnedEventId>> {
    let page = room.search(query, LIMIT, None).await?;
    Ok(page.events.into_iter().map(|(_, id)| id).collect())
}

/// The messages this browser saved whose text holds every word of `query`,
/// newest first. There is no search index here: they are searched as they
/// are.
#[cfg(target_family = "wasm")]
async fn matching(
    room: &Room,
    cache: &RoomEventCache,
    query: &str,
) -> anyhow::Result<Vec<OwnedEventId>> {
    let mut events = match saved(room).await {
        Ok(events) => events,
        Err(e) => {
            log::warn!("could not read the saved messages to search them: {e:#}");
            Vec::new()
        }
    };
    events.extend(cache.events().await.into_anyhow()?);
    events.sort_by_key(|event| std::cmp::Reverse(time_of(event)));
    let mut found = candidates(&events, query, &HashSet::new());
    found.truncate(LIMIT);
    Ok(found)
}

/// The room's messages in this browser's store.
#[cfg(target_family = "wasm")]
async fn saved(room: &Room) -> anyhow::Result<Vec<TimelineEvent>> {
    use matrix_sdk_common::cross_process_lock::MappedCrossProcessLockState::{Clean, Dirty};
    let client = room.client();
    let (Clean(store) | Dirty(store)) = client.event_cache_store().lock().await.into_anyhow()?;
    store
        .get_room_events(room.room_id(), Some("m.room.message"), None)
        .await
        .into_anyhow()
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
    fn a_search_finds_messages_by_their_edits() {
        use matrix_sdk::ruma::serde::Raw;
        let event = |id: &str, content: serde_json::Value| {
            TimelineEvent::from_plaintext(
                Raw::new(&serde_json::json!({
                    "type": "m.room.message",
                    "event_id": id,
                    "sender": "@ann:example.org",
                    "origin_server_ts": 5,
                    "content": content,
                }))
                .unwrap()
                .cast_unchecked(),
            )
        };
        let text = |id, body| event(id, serde_json::json!({"msgtype": "m.text", "body": body}));
        let events = [
            event(
                "$edit",
                serde_json::json!({
                    "msgtype": "m.text",
                    "body": "* soup for lunch",
                    "m.new_content": {"msgtype": "m.text", "body": "soup for lunch"},
                    "m.relates_to": {"rel_type": "m.replace", "event_id": "$old"},
                }),
            ),
            text("$both", "Lunch: soup!"),
            text("$one", "only lunch"),
            text("$older", "salad"),
        ];
        let ids = |wanted: &[&str]| {
            let wanted = wanted
                .iter()
                .map(|id| EventId::parse(id).unwrap())
                .collect();
            candidates(&events, &index_query("soup, lunch"), &wanted)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&[]), ["$old", "$both"]);
        assert_eq!(ids(&["$older"]), ["$old", "$both", "$older"]);
        assert_eq!(time_of(&events[1]), Some(5));

        let id = |event: &TimelineEvent| event.event_id().unwrap().to_string();
        let mut held = vec![events[0].clone(); 30];
        held.extend(vec![events[1].clone(); 99]);
        held.push(events[2].clone());
        let page = newest(&mut held);
        assert_eq!((page.len(), id(&page[0])), (100, "$one".into()));
        assert_eq!(newest(&mut held).len(), 30);
        assert!(newest(&mut held).is_empty());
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
