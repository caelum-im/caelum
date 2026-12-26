// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Notifying what came while no session ran and nothing woke one, as when
//! the phone was off: a push names only its own event, and pushes that could
//! not be delivered are dropped after a while.
//!
//! How far the account was synced is kept with it. A session that starts to
//! notify, not for the user to look at, reads the end of each room the sync
//! brings something new for, back to there, and notifies what the push rules
//! say, unless the user read it or answered elsewhere since.

use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use caelum_core::rt::time::Instant;
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::events::receipt::{ReceiptThread, ReceiptType};
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId, UInt, UserId};

use crate::{notify, push};

/// The file in the account's directory with the time of the latest event
/// synced.
const FILE: &str = "matrix-synced";
/// How often that is written while events come.
const SAVE_EVERY: Duration = Duration::from_secs(30);
/// Events looked at in each room, and notified at most.
const LOOKED_AT: u32 = 50;
const NOTIFIED: usize = 10;

/// How far the account was synced, and the rooms to look back in.
pub struct Missed {
    path: Option<PathBuf>,
    /// The latest event of earlier sessions; `None` if there were none.
    since: Option<i64>,
    /// The latest event so far.
    latest: i64,
    saved: Option<(i64, Instant)>,
    /// The session runs to notify.
    woken: bool,
    /// Rooms the sync brought something for, whether or not looked at yet.
    rooms: HashSet<OwnedRoomId>,
}

impl Missed {
    pub fn load(account_dir: Option<PathBuf>) -> Self {
        let path = account_dir.map(|dir| dir.join(FILE));
        let since = path
            .as_ref()
            .and_then(|path| caelum_core::fs::read_to_string(path).ok())
            .and_then(|text| text.trim().parse().ok());
        Self {
            path,
            since,
            latest: since.unwrap_or(0),
            saved: None,
            woken: false,
            rooms: HashSet::new(),
        }
    }

    /// The sync brought `events` of a room. Returns since when to look back
    /// in it, if that is due.
    pub fn synced(&mut self, room: &OwnedRoomId, events: &[TimelineEvent]) -> Option<i64> {
        self.reached(events.iter().filter_map(timestamp), caelum_core::now_ms());
        // Read receipts and the like bring no events.
        if events.is_empty() || !self.rooms.insert(room.clone()) {
            return None;
        }
        self.since.filter(|_| self.woken)
    }

    /// Notes the times of events. A server's clock may be ahead, which must
    /// not hide what comes until then.
    fn reached(&mut self, times: impl Iterator<Item = i64>, now: i64) {
        self.latest = times.fold(self.latest, |latest, time| latest.max(time.min(now)));
    }

    /// The session was started to notify. Returns the rooms already synced
    /// and since when to look back in them.
    pub fn woken(&mut self) -> Option<(Vec<OwnedRoomId>, i64)> {
        if std::mem::replace(&mut self.woken, true) {
            return None;
        }
        Some((self.rooms.iter().cloned().collect(), self.since?))
    }

    /// Keeps how far the account was synced, now and then, or `at_once`.
    pub fn save(&mut self, at_once: bool) {
        let due = self.saved.is_none_or(|(saved, at)| {
            saved != self.latest && (at_once || at.elapsed() > SAVE_EVERY)
        });
        if !due || self.latest == 0 {
            return;
        }
        if let Some(path) = &self.path
            && let Err(e) = caelum_core::fs::write(path, self.latest.to_string().as_bytes())
        {
            log::warn!("saving how far the account was synced: {e}");
        }
        self.saved = Some((self.latest, Instant::now()));
    }
}

fn timestamp(event: &TimelineEvent) -> Option<i64> {
    event
        .raw()
        .get_field::<i64>("origin_server_ts")
        .ok()
        .flatten()
}

/// Notifies what came to `room` after `since_ms`, oldest first.
pub async fn notify_missed(
    room: Room,
    since_ms: i64,
    notified: push::Notified,
    notifier: notify::Notifier,
) {
    let own = room.own_user_id().to_owned();
    let mut missed = match unread_since(&room, since_ms, &own).await {
        Ok(missed) => missed,
        Err(e) => {
            log::warn!("looking for missed messages in {}: {e}", room.room_id());
            return;
        }
    };
    let mut found = Vec::new();
    // The keys come together, so only the first message without one waits.
    let mut wait = true;
    for (id, event) in missed.drain(..) {
        let event = if wait {
            push::with_key(&room, &id, event).await
        } else {
            event
        };
        wait &= !push::encrypted(&event);
        let actions = match room.event_push_actions(event.raw()).await {
            Ok(actions) => actions.unwrap_or_default(),
            Err(e) => {
                log::warn!("push rules for a missed message: {e}");
                continue;
            }
        };
        if !actions.iter().any(|a| a.should_notify()) {
            continue;
        }
        let told = notify::Told::by(&actions);
        if let Some(notification) =
            notify::describe_event(event.raw(), told, &room, &own, since_ms).await
        {
            found.push((id, notification));
            if found.len() == NOTIFIED {
                break;
            }
        }
    }
    for (id, notification) in found.into_iter().rev() {
        if notified.first_time(&id) {
            notifier.send(&room.client(), notification);
        }
    }
}

/// Whether the user neither took nor declined a call with any device, nor saw
/// that it rang.
pub async fn unanswered(room: &Room, call: &AnySyncTimelineEvent, own: &UserId) -> bool {
    let before = i64::from(call.origin_server_ts().0) - 1;
    match unread_since(room, before, own).await {
        Ok(unread) => unread.iter().any(|(id, _)| id == call.event_id()),
        Err(e) => {
            log::warn!("whether a call was missed: {e}");
            true
        }
    }
}

/// The latest events of the room, newest first, down to `since_ms` or to
/// what the user read or wrote themselves.
async fn unread_since(
    room: &Room,
    since_ms: i64,
    own: &UserId,
) -> matrix_sdk::Result<Vec<(OwnedEventId, TimelineEvent)>> {
    let mut read = HashSet::new();
    for receipt in [ReceiptType::Read, ReceiptType::ReadPrivate] {
        for thread in [ReceiptThread::Unthreaded, ReceiptThread::Main] {
            if let Some((event, _)) = room
                .load_user_receipt(receipt.clone(), &thread, own)
                .await?
            {
                read.insert(event);
            }
        }
    }
    let mut options = MessagesOptions::backward();
    options.limit = UInt::from(LOOKED_AT);
    let page = room.messages(options).await?;
    Ok(page
        .chunk
        .into_iter()
        .map_while(|event| {
            let id = event.event_id()?.to_owned();
            let sender = event.raw().get_field::<String>("sender").ok().flatten();
            let ends = timestamp(&event).is_none_or(|time| time <= since_ms)
                || read.contains(&id)
                || sender.as_deref() == Some(own.as_str());
            (!ends).then_some((id, event))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::{owned_room_id, serde::Raw};

    fn event(time: i64) -> TimelineEvent {
        let json = serde_json::json!({
            "type": "m.room.message", "event_id": format!("${time}"), "sender": "@bob:example.org",
            "origin_server_ts": time, "content": {"msgtype": "m.text", "body": "hi"},
        });
        TimelineEvent::from_plaintext(Raw::from_json_string(json.to_string()).unwrap())
    }

    #[test]
    fn rooms_are_looked_back_in_once_a_wake() {
        let dir = std::env::temp_dir().join(format!("anemo-missed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let room = owned_room_id!("!a:example.org");
        let other = owned_room_id!("!b:example.org");

        // The first session has nothing to look back to.
        let mut first = Missed::load(Some(dir.clone()));
        assert_eq!(first.woken(), None);
        assert_eq!(first.synced(&room, &[event(500), event(400)]), None);
        first.save(true);

        let mut next = Missed::load(Some(dir.clone()));
        // Synced before the wake was heard of.
        assert_eq!(next.synced(&room, &[event(900)]), None);
        assert_eq!(next.woken(), Some((vec![room.clone()], 500)));
        assert_eq!(next.woken(), None);
        assert_eq!(next.synced(&room, &[event(950)]), None);
        assert_eq!(next.synced(&other, &[]), None);
        assert_eq!(next.synced(&other, &[event(910)]), Some(500));

        // Opened for the user to look at, nothing is looked for.
        let mut opened = Missed::load(Some(dir.clone()));
        assert_eq!(opened.synced(&room, &[event(900)]), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_clock_ahead_does_not_hide_what_comes() {
        let mut missed = Missed::load(None);
        missed.reached([10, 5000].into_iter(), 100);
        assert_eq!(missed.latest, 100);
    }
}
