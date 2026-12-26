// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The user's live location (MSC3489, MSC3672): a state event says that they
//! share where they are and for how long, and messages say where that is as
//! they move.
//!
//! One task per account follows the device while any room is to know, so that
//! it goes on while the UI rests. What runs is kept on this device, without
//! the places, to go on after a restart, or to end what could not be ended.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail};
use caelum_core::rt::{self, JoinHandle};
use caelum_core::{
    AccountId, BackendContext, ConversationId, EventSink, Following, LiveShare, Location,
    LocationFollower, Storage, TimelineEvent, now_ms,
};
use matrix_sdk::config::RequestConfig;
use matrix_sdk::deserialized_responses::SyncOrStrippedState;
use matrix_sdk::ruma::events::beacon::BeaconEventContent;
use matrix_sdk::ruma::events::beacon_info::BeaconInfoEventContent;
use matrix_sdk::ruma::events::{StateEventType, SyncStateEvent};
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, OwnedEventId, OwnedRoomId, UInt};
use matrix_sdk::{Client, Room, RoomState};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::error::SdkResult as _;

/// The least time between two places, in milliseconds.
const PACE: i64 = 10_000;
/// Someone who stays where they are says so this often, so that others see
/// that they still share.
const STILL_THERE: i64 = 5 * 60_000;
/// Moving less than this many metres is not worth a message.
const STEP: f64 = 10.;
/// How long the device may take to find out where it is, and the user to
/// allow that.
const PATIENCE: i64 = 120_000;
/// A place from longer before the user shared it may be where they were.
const FRESH: i64 = 60_000;
/// When to try again to end what could not be ended.
const RETRY: i64 = 30_000;
/// How often to look at what is due.
const TICK: Duration = Duration::from_secs(5);
/// How long the server has to take an event.
const ANSWER: Duration = Duration::from_secs(20);
/// How long signing out waits for the shares to end.
const FAREWELL: Duration = Duration::from_secs(5);

/// Where an account keeps its shares.
const FILE: &str = "live-locations.json";

/// Where the device was, and when.
type Seen = (Location, i64);

/// A room that is told where the user is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Share {
    room: OwnedRoomId,
    duration_ms: u64,
    /// The event that said so, and the time it gave; `None` until sent.
    started: Option<(OwnedEventId, i64)>,
    /// The user wants no more of it: only to tell the room is left.
    ending: bool,
    /// When the user asked for it.
    #[serde(skip)]
    asked_ms: i64,
    /// The event to start it is on its way.
    #[serde(skip)]
    starting: bool,
    /// The last place the room was told.
    #[serde(skip)]
    told: Option<Seen>,
    /// When something was last tried.
    #[serde(skip)]
    tried_ms: i64,
}

impl Share {
    fn new(room: OwnedRoomId, duration_ms: u64, now: i64) -> Self {
        Self {
            room,
            duration_ms,
            started: None,
            ending: false,
            asked_ms: now,
            starting: false,
            told: None,
            tried_ms: 0,
        }
    }

    fn until_ms(&self) -> Option<i64> {
        let duration = i64::try_from(self.duration_ms).unwrap_or(i64::MAX);
        self.started
            .as_ref()
            .map(|(_, at)| at.saturating_add(duration))
    }

    fn over(&self, now: i64) -> bool {
        self.until_ms().is_some_and(|until| until <= now)
    }

    /// What to tell the room now, if anything.
    fn due(&mut self, here: Option<&Seen>, now: i64) -> Option<Task> {
        let Some((event, started_ms)) = &self.started else {
            let (place, seen_ms) = here?;
            if self.starting || self.ending || self.asked_ms - seen_ms > FRESH {
                return None;
            }
            self.starting = true;
            return Some(Task::Start {
                duration_ms: self.duration_ms,
                place: (place.clone(), *seen_ms),
            });
        };
        if self.ending {
            if now - self.tried_ms < RETRY {
                return None;
            }
            self.tried_ms = now;
            return Some(Task::End {
                duration_ms: self.duration_ms,
                started_ms: *started_ms,
            });
        }
        let here = here?;
        if now - self.tried_ms < PACE || !worth_telling(self.told.as_ref(), here) {
            return None;
        }
        self.tried_ms = now;
        Some(Task::Move {
            event: event.clone(),
            started_ms: *started_ms,
            place: here.clone(),
        })
    }
}

/// Whether the room should hear of `here`, having been told `told`.
fn worth_telling(told: Option<&Seen>, here: &Seen) -> bool {
    let Some((before, before_ms)) = told else {
        return true;
    };
    let (place, at_ms) = here;
    // The device never knows exactly: within that, it may not have moved.
    let step = place.accuracy.unwrap_or(0.).max(STEP);
    match at_ms - before_ms {
        ..PACE => false,
        STILL_THERE.. => true,
        _ => before.distance(place) > step,
    }
}

/// Something to tell a room.
#[derive(Debug, PartialEq)]
enum Task {
    Start {
        duration_ms: u64,
        place: Seen,
    },
    Move {
        event: OwnedEventId,
        started_ms: i64,
        place: Seen,
    },
    End {
        duration_ms: u64,
        started_ms: i64,
    },
}

/// How that went.
enum Outcome {
    Started {
        event: OwnedEventId,
        at_ms: i64,
        /// The place, where the room has that too.
        told: Option<Seen>,
    },
    Told(Seen),
    /// The share is over.
    Ended,
    /// It never began, for the reason given.
    Refused(anyhow::Error),
    /// To try again.
    Failed,
}

enum Ask {
    Start(OwnedRoomId, u64),
    Stop(OwnedRoomId),
    /// Ends every share, and then the task.
    Finish(oneshot::Sender<()>),
}

/// Until when an account that does not run shares where the user is, in
/// milliseconds; `None` if it does not.
pub fn live_share_until(storage: &Storage, account: &AccountId) -> Option<i64> {
    let shares = kept(&storage.account_dir(account).ok()?.join(FILE));
    let on = shares.iter().filter(|share| !share.ending);
    let until = on.filter_map(Share::until_ms).max()?;
    (until > now_ms()).then_some(until)
}

/// What an earlier session left.
fn kept(file: &Path) -> Vec<Share> {
    let bytes = caelum_core::fs::read(file).ok();
    bytes
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The shares of an account.
pub(crate) struct LiveLocations {
    asks: mpsc::UnboundedSender<Ask>,
    task: JoinHandle<()>,
}

impl LiveLocations {
    /// Goes on with the shares an earlier session left.
    pub(crate) fn resume(client: Client, ctx: &BackendContext) -> Self {
        let (asks, asked) = mpsc::unbounded_channel();
        let file = ctx.storage.account_dir(&ctx.account).ok();
        let file = file.map(|dir| dir.join(FILE));
        let shares = file.as_deref().map(kept).unwrap_or_default();
        let sharing = Sharing {
            client,
            events: ctx.events.clone(),
            follower: ctx.follow_location.clone(),
            file,
            shares,
            feed: None,
            here: None,
            telling: None,
            shown: Vec::new(),
        };
        Self {
            asks,
            task: rt::spawn(sharing.run(asked)),
        }
    }

    pub(crate) async fn start(&self, room: &Room, duration_ms: u64) -> Result<()> {
        let levels = room.power_levels_or_default().await;
        if !levels.user_can_send_state(room.own_user_id(), StateEventType::BeaconInfo) {
            bail!(
                "This room does not let you share a live location. Its admins can allow that in \
                 the room's permissions."
            );
        }
        let _ = self
            .asks
            .send(Ask::Start(room.room_id().to_owned(), duration_ms));
        Ok(())
    }

    pub(crate) fn stop(&self, room: &Room) {
        let _ = self.asks.send(Ask::Stop(room.room_id().to_owned()));
    }

    /// Leaves the shares for the next session.
    pub(crate) fn pause(&self) {
        self.task.abort();
    }

    /// Ends every share, as nothing will go on with them.
    pub(crate) async fn finish(&self) {
        let (done, finished) = oneshot::channel();
        let _ = self.asks.send(Ask::Finish(done));
        if rt::time::timeout(FAREWELL, finished).await.is_err() {
            log::warn!("live locations may go on showing until their time is up");
        }
        self.task.abort();
    }
}

struct Sharing {
    client: Client,
    events: EventSink,
    follower: Option<LocationFollower>,
    file: Option<PathBuf>,
    shares: Vec<Share>,
    /// Where the device goes, while anyone is to know.
    feed: Option<Following>,
    here: Option<Seen>,
    /// The rooms being told something: one round at a time, so that each
    /// hears things in order.
    telling: Option<JoinHandle<Vec<(OwnedRoomId, Outcome)>>>,
    /// What the UI was last told.
    shown: Vec<LiveShare>,
}

impl Sharing {
    async fn run(mut self, mut asked: mpsc::UnboundedReceiver<Ask>) {
        let mut finished = None;
        loop {
            self.step(now_ms());
            if finished.is_some() && self.shares.is_empty() {
                return;
            }
            tokio::select! {
                ask = asked.recv() => match ask {
                    Some(Ask::Start(room, duration_ms)) => self.begin(room, duration_ms),
                    Some(Ask::Stop(room)) => self.end(|share| share.room == room),
                    Some(Ask::Finish(done)) => {
                        self.end(|_| true);
                        // Dropping it once this returns tells that.
                        finished = Some(done);
                    }
                    None => return,
                },
                found = async {
                    match &self.feed {
                        Some(feed) => feed.places.recv().await.ok(),
                        None => std::future::pending().await,
                    }
                } => self.found(found),
                outcomes = async {
                    match &mut self.telling {
                        Some(telling) => telling.await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.telling = None;
                    match outcomes {
                        Ok(outcomes) => self.settle(outcomes),
                        // Nothing will come of what was starting.
                        Err(_) => self.shares.retain(|share| !share.starting),
                    }
                    self.save();
                }
                _ = rt::time::sleep(TICK), if !self.shares.is_empty() => {}
            }
        }
    }

    fn begin(&mut self, room: OwnedRoomId, duration_ms: u64) {
        if self.follower.is_none() {
            self.events
                .error("This device does not tell Anemo where it is.");
            return;
        }
        match self.shares.iter().position(|share| share.room == room) {
            Some(ix) if !self.shares[ix].ending => return,
            // Its start would arrive after this one's.
            Some(ix) if self.shares[ix].starting => {
                self.events
                    .error("The last live location is still ending. Try again in a moment.");
                return;
            }
            // The new one takes the place of what is left to end.
            Some(ix) => drop(self.shares.remove(ix)),
            None => {}
        }
        self.shares.push(Share::new(room, duration_ms, now_ms()));
    }

    fn end(&mut self, which: impl Fn(&Share) -> bool) {
        for share in self.shares.iter_mut().filter(|share| which(share)) {
            share.ending = true;
            share.tried_ms = 0;
        }
        self.save();
    }

    /// The device said where it is; or why it does not, or nothing if the
    /// user does not let it.
    fn found(&mut self, found: Option<Result<Location, String>>) {
        match found {
            Some(Ok(place)) => self.here = Some((place, now_ms())),
            refused => {
                self.feed = None;
                if let Some(Err(problem)) = refused {
                    self.events.error(problem);
                }
                self.end(|_| true);
            }
        }
    }

    /// Does what is due at `now`.
    fn step(&mut self, now: i64) {
        let before = self.shares.len();
        self.shares.retain(|share| {
            let never_began = share.ending && share.started.is_none() && !share.starting;
            !never_began && !share.over(now)
        });
        let lost = |share: &Share| {
            share.started.is_none() && !share.starting && now - share.asked_ms > PATIENCE
        };
        if self.shares.iter().any(lost) {
            self.shares.retain(|share| !lost(share));
            self.events
                .error("The device could not find out where it is.");
        }
        if self.shares.len() != before {
            self.save();
        }
        if self.shares.iter().all(|share| share.ending) {
            self.feed = None;
            self.here = None;
        } else if self.feed.is_none() {
            self.feed = self.follower.as_ref().map(|follow| follow());
        }
        if self.telling.is_none() {
            let here = self.here.as_ref();
            let due: Vec<_> = self
                .shares
                .iter_mut()
                .filter_map(|share| Some((share.room.clone(), share.due(here, now)?)))
                .collect();
            if !due.is_empty() {
                self.telling = Some(rt::spawn(tell(self.client.clone(), due)));
            }
        }
        self.show();
    }

    fn settle(&mut self, outcomes: Vec<(OwnedRoomId, Outcome)>) {
        for (room, outcome) in outcomes {
            let Some(ix) = self.shares.iter().position(|share| share.room == room) else {
                continue;
            };
            let share = &mut self.shares[ix];
            match outcome {
                Outcome::Started { event, at_ms, told } => {
                    share.starting = false;
                    share.started = Some((event, at_ms));
                    share.told = told;
                }
                Outcome::Told(place) => share.told = Some(place),
                Outcome::Ended => drop(self.shares.remove(ix)),
                Outcome::Refused(problem) => {
                    self.shares.remove(ix);
                    self.events.error(format!(
                        "Your live location could not be shared: {problem:#}"
                    ));
                }
                Outcome::Failed => {}
            }
        }
    }

    /// Tells the UI what runs, when that changed.
    fn show(&mut self) {
        let shown: Vec<LiveShare> = self
            .shares
            .iter()
            .filter(|share| !share.ending)
            .map(|share| LiveShare {
                conversation: ConversationId(share.room.to_string()),
                until_ms: share.until_ms(),
            })
            .collect();
        if shown != self.shown {
            self.shown = shown.clone();
            self.events.send(TimelineEvent::LiveShares(shown));
        }
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let begun: Vec<&Share> = self.shares.iter().filter(|s| s.started.is_some()).collect();
        let saved = match begun.is_empty() {
            true if !caelum_core::fs::exists(file) => return,
            _ => serde_json::to_vec(&begun).map_err(std::io::Error::from),
        };
        if let Err(e) = saved.and_then(|bytes| caelum_core::fs::write_atomic(file, &bytes)) {
            log::warn!("keeping the live locations: {e}");
        }
    }
}

/// Tells each room what is due there.
async fn tell(client: Client, due: Vec<(OwnedRoomId, Task)>) -> Vec<(OwnedRoomId, Outcome)> {
    let told = due.into_iter().map(|(id, task)| {
        let room = client.get_room(&id);
        async move {
            let outcome = match room.filter(|room| room.state() == RoomState::Joined) {
                Some(room) => tell_room(&room, task).await,
                // Nobody there hears from the user any more.
                None => Outcome::Ended,
            };
            (id, outcome)
        }
    });
    futures_util::future::join_all(told).await
}

async fn tell_room(room: &Room, task: Task) -> Outcome {
    match task {
        Task::Start { duration_ms, place } => {
            let at_ms = now_ms();
            let event = match send_info(room, duration_ms, at_ms, true).await {
                Ok(event) => event,
                Err(e) => return Outcome::Refused(e),
            };
            let sent = send_place(room, event.clone(), &place).await;
            if let Err(e) = &sent {
                log::warn!("sending the live location's first place: {e:#}");
            }
            Outcome::Started {
                event,
                at_ms,
                told: sent.is_ok().then_some(place),
            }
        }
        Task::Move {
            event,
            started_ms,
            place,
        } => {
            if replaced(room, &event, started_ms).await {
                return Outcome::Ended;
            }
            match send_place(room, event, &place).await {
                Ok(()) => Outcome::Told(place),
                Err(e) => {
                    log::warn!("sending the live location: {e:#}");
                    Outcome::Failed
                }
            }
        }
        Task::End {
            duration_ms,
            started_ms,
        } => match send_info(room, duration_ms, started_ms, false).await {
            Ok(_) => Outcome::Ended,
            Err(e) => {
                log::warn!("ending the live location: {e:#}");
                Outcome::Failed
            }
        },
    }
}

/// Says that the user shares where they are, or, not `live`, no longer.
async fn send_info(
    room: &Room,
    duration_ms: u64,
    started_ms: i64,
    live: bool,
) -> Result<OwnedEventId> {
    let duration = Duration::from_millis(duration_ms);
    let content = BeaconInfoEventContent::new(None, duration, live, Some(timestamp(started_ms)));
    let own = room.own_user_id();
    let sending = room.send_state_event_for_key(own, content);
    let sent = rt::time::timeout(ANSWER, sending).await;
    let Ok(sent) = sent else {
        bail!("the server does not answer");
    };
    Ok(sent.into_anyhow()?.event_id)
}

async fn send_place(room: &Room, event: OwnedEventId, (place, at_ms): &Seen) -> Result<()> {
    let content = BeaconEventContent::new(event, place.uri(), Some(timestamp(*at_ms)));
    // A later place takes the place of one that does not get through.
    let sending = room
        .send(content)
        .with_request_config(RequestConfig::new().disable_retry().timeout(ANSWER));
    sending.await.into_anyhow()?;
    Ok(())
}

/// Whether the user ended the share, or began another, on another device.
async fn replaced(room: &Room, event: &OwnedEventId, started_ms: i64) -> bool {
    let current = room
        .get_state_event_static_for_key::<BeaconInfoEventContent, _>(room.own_user_id())
        .await;
    let Ok(Some(current)) = current else {
        return false;
    };
    match current.deserialize() {
        Ok(SyncOrStrippedState::Sync(SyncStateEvent::Original(info))) => {
            // What came before this share may be all that synced so far.
            let at_ms = i64::from(info.content.ts.0);
            info.event_id != *event
                && (at_ms > started_ms || (at_ms == started_ms && !info.content.live))
        }
        _ => false,
    }
}

fn timestamp(ms: i64) -> MilliSecondsSinceUnixEpoch {
    MilliSecondsSinceUnixEpoch(UInt::try_from(ms).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use matrix_sdk::ruma::{owned_event_id, owned_room_id};

    fn seen(latitude: f64, at_ms: i64) -> Seen {
        (Location::new(latitude, 13.).unwrap(), at_ms)
    }

    /// A share asked for at 1,000,000 that runs since then for an hour.
    fn running() -> Share {
        Share {
            started: Some((owned_event_id!("$share"), 1_000_000)),
            ..Share::new(owned_room_id!("!room:example.org"), 3_600_000, 1_000_000)
        }
    }

    #[test]
    fn a_share_starts_once_the_device_knows_where_it_is() {
        let mut share = Share::new(owned_room_id!("!room:example.org"), 60_000, 1_000_000);
        assert_eq!(share.due(None, 1_000_000), None);
        assert_eq!(share.due(Some(&seen(52., 900_000)), 1_000_000), None);
        let started = share.due(Some(&seen(52., 1_001_000)), 1_001_000);
        assert!(matches!(started, Some(Task::Start { .. })), "{started:?}");
        // Only once.
        assert_eq!(share.due(Some(&seen(52., 1_002_000)), 1_002_000), None);
    }

    #[test]
    fn places_go_out_when_the_user_moved_and_not_too_often() {
        let before = seen(52., 0);
        assert!(worth_telling(None, &before));
        // About 111 metres further.
        assert!(!worth_telling(Some(&before), &seen(52.001, 9_000)));
        assert!(worth_telling(Some(&before), &seen(52.001, 10_000)));
        assert!(!worth_telling(Some(&before), &seen(52.00001, 10_000)));
        assert!(worth_telling(Some(&before), &seen(52.00001, STILL_THERE)));
        // The same place as before is no news, however long ago that was.
        assert!(!worth_telling(Some(&before), &before));
        let mut vague = seen(52.001, 10_000);
        vague.0.accuracy = Some(500.);
        assert!(!worth_telling(Some(&before), &vague));
    }

    #[test]
    fn a_share_that_ends_tells_no_more_places() {
        let mut share = running();
        let here = seen(52., 1_020_000);
        assert!(matches!(
            share.due(Some(&here), 1_020_000),
            Some(Task::Move { .. })
        ));
        share.ending = true;
        share.tried_ms = 0;
        let end = Task::End {
            duration_ms: 3_600_000,
            started_ms: 1_000_000,
        };
        assert_eq!(share.due(Some(&here), 1_021_000), Some(end));
        // It tries again later, until the time is up.
        assert_eq!(share.due(Some(&here), 1_022_000), None);
        assert!(share.due(None, 1_021_000 + RETRY).is_some());
        assert!(!share.over(4_599_999) && share.over(4_600_000));
    }

    #[test]
    fn an_account_that_does_not_run_still_shares() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let account = AccountId("a".into());
        assert_eq!(live_share_until(&storage, &account), None);
        let keep = |share: Share| {
            let file = storage.account_dir(&account).unwrap().join(FILE);
            std::fs::write(file, serde_json::to_vec(&[share]).unwrap()).unwrap();
            live_share_until(&storage, &account)
        };
        assert_eq!(keep(running()), None, "its time is up");
        let now = now_ms();
        let on = Share {
            started: Some((owned_event_id!("$share"), now)),
            ..running()
        };
        assert_eq!(keep(on.clone()), Some(now + 3_600_000));
        assert_eq!(keep(Share { ending: true, ..on }), None);
    }

    #[test]
    fn what_is_kept_says_nothing_of_the_places() {
        let share = Share {
            told: Some(seen(52.5, 1)),
            tried_ms: 1,
            ..running()
        };
        let kept = serde_json::to_string(&share).unwrap();
        assert!(!kept.contains("52.5"), "{kept}");
        let read: Share = serde_json::from_str(&kept).unwrap();
        assert_eq!((read.until_ms(), read.told), (Some(4_600_000), None));
    }
}
