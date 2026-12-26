// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Loading the whole history of the rooms in the background to search it,
//! if the user wants that: after the last months (see `search`), one room
//! after the other, the ones active last first, to its start. The messages
//! loaded stay on this device, so it goes on where it was after a restart.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use matrix_sdk::Client;
use matrix_sdk::ruma::{OwnedRoomId, RoomId};
use tokio::sync::{Notify, watch};

use crate::error::SdkResult as _;
use crate::search::Reach;

/// How many events to ask the server for at a time.
const PAGE: u16 = 100;
/// Between two of those, so that other requests are not held up.
const PAUSE: Duration = Duration::from_secs(1);
/// Of a room with more events than this, only the newest are loaded, as
/// they are in memory meanwhile.
const MOST: usize = if cfg!(any(target_os = "android", target_family = "wasm")) {
    20_000
} else {
    100_000
};
/// How long until it looks again for rooms that failed, were open or were
/// joined since.
const AGAIN: Duration = Duration::from_secs(10 * 60);
/// Away for longer, the messages missed may be more than are loaded for a
/// room without asking, and all rooms are gone through again.
const LONG_AWAY_MS: i64 = 28 * 24 * 60 * 60 * 1000;

/// How far each room's history is loaded.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct Loaded {
    /// When it was last looked after.
    at_ms: i64,
    /// The rooms loaded to their start.
    whole: HashSet<OwnedRoomId>,
    /// The rooms with more than [`MOST`] events.
    long: HashSet<OwnedRoomId>,
}

impl Loaded {
    fn read(file: &Path, now_ms: i64) -> Self {
        caelum_core::fs::read(file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .filter(|loaded: &Self| (0..LONG_AWAY_MS).contains(&(now_ms - loaded.at_ms)))
            .unwrap_or_default()
    }

    fn write(&self, file: &Path) {
        let written = serde_json::to_vec(self)
            .map_err(std::io::Error::from)
            .and_then(|bytes| caelum_core::fs::write_atomic(file, &bytes));
        if let Err(e) = written {
            log::warn!("could not note which rooms are loaded: {e}");
        }
    }

    fn has(&self, room: &RoomId) -> bool {
        self.whole.contains(room) || self.long.contains(room)
    }

    /// What a search of `room` says about how far it went, where that is
    /// more than the last months.
    pub(crate) fn note(&self, room: &RoomId) -> Option<String> {
        if self.whole.contains(room) {
            Some("Searched all messages of this chat.".to_owned())
        } else if self.long.contains(room) {
            Some(format!(
                "Searched about the newest {},000 messages of this chat.",
                MOST / 1000
            ))
        } else {
            None
        }
    }
}

/// The file that says which rooms are loaded, next to the search's marker,
/// and like that one to be removed with the stores.
pub(crate) fn file(account_dir: &Path) -> PathBuf {
    if cfg!(target_family = "wasm") {
        account_dir.join("matrix-history")
    } else {
        account_dir.join("matrix").join("history-loaded")
    }
}

/// What was loaded before, until [`load`] tells more.
pub(crate) fn before(file: &Path) -> Loaded {
    Loaded::read(file, caelum_core::now_ms())
}

/// Loads the history of all joined rooms, once the last months are, and
/// that of rooms joined later. Leaves alone the rooms in `open`, whose
/// timelines would grow with it. Calls `check` after each room, for the
/// messages that have expired.
pub(crate) async fn load(
    client: Client,
    file: PathBuf,
    mut reach: watch::Receiver<Reach>,
    open: watch::Receiver<HashSet<OwnedRoomId>>,
    loaded: watch::Sender<Loaded>,
    check: Arc<Notify>,
) {
    if reach.wait_for(|r| *r == Reach::Months).await.is_err() {
        return;
    }
    loop {
        let mut rooms = client.joined_rooms();
        rooms.sort_by_key(|room| std::cmp::Reverse(room.recency_stamp()));
        for room in rooms {
            let id = room.room_id();
            if loaded.borrow().has(id) || open.borrow().contains(id) {
                continue;
            }
            match load_room(&client, id, &open).await {
                Ok(Some(whole)) => {
                    loaded.send_modify(|loaded| {
                        let rooms = if whole {
                            &mut loaded.whole
                        } else {
                            &mut loaded.long
                        };
                        rooms.insert(id.to_owned());
                        loaded.at_ms = caelum_core::now_ms();
                    });
                    loaded.borrow().write(&file);
                    check.notify_one();
                }
                Ok(None) => {}
                Err(e) => log::info!("loading a room's history: {e:#}"),
            }
        }
        loaded.send_modify(|loaded| loaded.at_ms = caelum_core::now_ms());
        loaded.borrow().write(&file);
        caelum_core::rt::time::sleep(AGAIN).await;
    }
}

/// Loads a room's history. Says whether that was all of it, or nothing if
/// the room was opened meanwhile.
async fn load_room(
    client: &Client,
    room: &RoomId,
    open: &watch::Receiver<HashSet<OwnedRoomId>>,
) -> anyhow::Result<Option<bool>> {
    let cache = client
        .event_cache()
        .ok_or_else(|| anyhow::anyhow!("messages are not kept here"))?;
    let (cache, _tasks) = cache.room(room).await.into_anyhow()?;
    // Once the last subscriber goes, the SDK drops all but the newest
    // events from memory.
    let (held, _subscriber) = cache.subscribe().await.into_anyhow()?;
    let mut events = held.len();
    drop(held);
    loop {
        if open.borrow().contains(room) {
            return Ok(None);
        }
        let page = cache
            .pagination()
            .run_backwards_once(PAGE)
            .await
            .into_anyhow()?;
        events += page.events.len();
        if page.reached_start {
            return Ok(Some(true));
        }
        if events >= MOST {
            return Ok(Some(false));
        }
        if page.from_network {
            caelum_core::rt::time::sleep(PAUSE).await;
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn what_is_loaded_is_remembered_unless_long_ago() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history-loaded");
        let (whole, long) = ("!a:example.org", "!b:example.org");
        let id = |id: &str| OwnedRoomId::try_from(id).unwrap();
        let loaded = Loaded {
            at_ms: 1000,
            whole: [id(whole)].into(),
            long: [id(long)].into(),
        };
        loaded.write(&file);
        let read = Loaded::read(&file, 2000);
        assert_eq!(read, loaded);
        assert!(read.has(&id(whole)) && read.has(&id(long)));
        assert!(read.note(&id(whole)).unwrap().contains("all messages"));
        assert!(read.note(&id(long)).unwrap().contains("100,000"));
        assert_eq!(read.note(&id("!c:example.org")), None);
        assert_eq!(Loaded::read(&file, 1000 + LONG_AWAY_MS), Loaded::default());
    }
}
