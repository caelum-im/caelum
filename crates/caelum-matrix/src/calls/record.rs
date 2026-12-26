// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! How the calls in a room went, by the events about them, so that the
//! conversation can say so. What rings shows as a message; the others only
//! say what became of it.

use std::collections::{HashMap, HashSet};

use caelum_core::{CallCourse, CallOutcome, CallRecord, Message, MessageKind};
use futures_util::{Stream, StreamExt as _};
use matrix_sdk::Room;
use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::event_cache::RoomEventCacheUpdate;
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedEventId, OwnedUserId};
use matrix_sdk_ui::eyeball_im::VectorDiff;
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;

use super::rtc::{self, Member};
use super::{Envelope, legacy, presence};

const NEVER: i64 = i64::MAX;
/// The device of who called, where nothing says which it was.
const UNSEEN: &str = "\0";

/// If an event calls others: whether with pictures.
fn calls(kind: &str, content: &Value) -> Option<bool> {
    match kind {
        legacy::INVITE => {
            let offer = content["offer"]["sdp"].as_str().unwrap_or_default();
            Some(legacy::has_pictures(offer))
        }
        rtc::NOTICE | rtc::NOTICE_STABLE => Some(content["m.call.intent"] == "video"),
        _ => None,
    }
}

/// The call an event starts, before anything is known of how it went.
pub(crate) fn started(raw: &Raw<AnySyncTimelineEvent>) -> Option<CallRecord> {
    let event = raw.deserialize_as_unchecked::<Envelope>().ok()?;
    Some(CallRecord {
        video: calls(&event.kind, &event.content)?,
        outcome: CallOutcome::Unknown,
    })
}

/// The call an event has devices ring for, as it is told of once they no
/// longer do.
pub(crate) fn rang(raw: &Raw<AnySyncTimelineEvent>) -> Option<CallRecord> {
    let event = raw.deserialize_as_unchecked::<Envelope>().ok()?;
    let rings = event.kind == legacy::INVITE || event.content["notification_type"] == "ring";
    if !rings || event.age() <= CallCourse::RINGS {
        return None;
    }
    Some(CallRecord {
        video: calls(&event.kind, &event.content)?,
        outcome: CallOutcome::Unanswered,
    })
}

/// A call between two whose devices connect to each other.
#[derive(Default)]
struct Direct {
    course: CallCourse,
    /// Who ended it, and when.
    hung_up: Vec<(OwnedUserId, i64)>,
}

/// Something that rings.
struct Started {
    by: OwnedUserId,
    at: i64,
    /// The id of the call it is of, unless it is of the room's.
    call: Option<String>,
}

/// A device came to the room's call, or left it.
struct Move {
    at: i64,
    user: OwnedUserId,
    /// Tells the user's devices apart.
    device: String,
    /// Until when it counts as there; `None` if it left.
    until: Option<i64>,
}

/// The events of a room as they are loaded and come, those there are first.
pub(crate) async fn events(room: &Room) -> impl Stream<Item = Vec<Raw<AnySyncTimelineEvent>>> {
    let cache = match room.client().event_cache() {
        Some(cache) => cache.room(room.room_id()).await.ok(),
        None => None,
    };
    let listening = match cache {
        Some((cache, tasks)) => match cache.subscribe().await {
            Ok((there, listening)) => Some((there, listening, cache, tasks)),
            Err(e) => {
                log::warn!("call: what became of those in {}: {e}", room.room_id());
                None
            }
        },
        None => None,
    };
    let raw = |events: Vec<TimelineEvent>| {
        let raw = events.iter().map(|event| event.raw().clone());
        raw.collect::<Vec<_>>()
    };
    futures_util::stream::iter(listening).flat_map(move |(there, listening, cache, tasks)| {
        let first = futures_util::stream::iter([raw(there)]);
        let later = futures_util::stream::unfold(
            (listening, cache, tasks),
            move |(mut listening, cache, tasks)| async move {
                let came = loop {
                    match listening.recv().await {
                        Ok(RoomEventCacheUpdate::UpdateTimelineEvents(update)) => {
                            break update.diffs.into_iter().flat_map(new_in).collect();
                        }
                        Ok(_) => {}
                        Err(RecvError::Lagged(_)) => {
                            break cache.events().await.unwrap_or_default();
                        }
                        Err(RecvError::Closed) => return None,
                    }
                };
                Some((raw(came), (listening, cache, tasks)))
            },
        );
        first.chain(later)
    })
}

/// The events a change brings.
fn new_in(diff: VectorDiff<TimelineEvent>) -> Vec<TimelineEvent> {
    match diff {
        VectorDiff::Append { values } | VectorDiff::Reset { values } => {
            values.into_iter().collect()
        }
        VectorDiff::PushFront { value }
        | VectorDiff::PushBack { value }
        | VectorDiff::Insert { value, .. }
        | VectorDiff::Set { value, .. } => vec![value],
        VectorDiff::Clear
        | VectorDiff::PopFront
        | VectorDiff::PopBack
        | VectorDiff::Remove { .. }
        | VectorDiff::Truncate { .. } => Vec::new(),
    }
}

/// What is known of the calls of a room.
#[derive(Default)]
pub(crate) struct Records {
    /// Anyone calling there means the other one.
    two: bool,
    seen: HashSet<OwnedEventId>,
    started: HashMap<OwnedEventId, Started>,
    direct: HashMap<String, Direct>,
    /// The notices that someone does not want to be in the call of.
    declined: HashSet<String>,
    moves: Vec<Move>,
}

impl Records {
    pub fn new(two: bool) -> Self {
        Self {
            two,
            ..Self::default()
        }
    }

    /// Takes in an event of the room. Returns whether it is about a call.
    pub fn learn(&mut self, raw: &Raw<AnySyncTimelineEvent>) -> bool {
        let kind = raw.get_field::<String>("type").ok().flatten();
        let Some(kind) = kind.filter(|kind| {
            super::is_call(kind)
                || [presence::MEMBER, presence::MEMBER_STABLE].contains(&kind.as_str())
                || presence::STICKY_MEMBER.contains(&kind.as_str())
        }) else {
            return false;
        };
        let Ok(event) = raw.deserialize_as_unchecked::<Envelope>() else {
            return false;
        };
        if !self.seen.insert(event.event_id.clone()) {
            return false;
        }
        let (at, content) = (event.origin_server_ts, &event.content);
        let call = content["call_id"].as_str().unwrap_or_default().to_owned();
        match &*kind {
            legacy::INVITE | rtc::NOTICE | rtc::NOTICE_STABLE => {
                let started = Started {
                    by: event.sender,
                    at,
                    call: (kind == legacy::INVITE).then_some(call),
                };
                self.started.insert(event.event_id, started);
            }
            "m.call.answer" => {
                let direct = self.direct.entry(call).or_default();
                direct.course.taken_at(at);
            }
            "m.call.reject" => self.direct.entry(call).or_default().course.declined = true,
            "m.call.hangup" => {
                let direct = self.direct.entry(call).or_default();
                direct.course.over_at(at);
                match content["reason"].as_str() {
                    Some("replaced") => direct.course.replaced = true,
                    Some("invite_timeout") => {}
                    _ => direct.hung_up.push((event.sender, at)),
                }
            }
            rtc::DECLINE | rtc::DECLINE_STABLE => {
                if let Some(of) = content["m.relates_to"]["event_id"].as_str() {
                    self.declined.insert(of.to_owned());
                }
            }
            presence::MEMBER | presence::MEMBER_STABLE => {
                let there = Member::read(content, &event.sender, at);
                self.moves.push(Move {
                    at,
                    user: event.sender,
                    device: event.state_key.unwrap_or_default(),
                    until: there.map(|member| member.until),
                });
            }
            kind if presence::STICKY_MEMBER.contains(&kind) => {
                let there = Member::read_sticky(content, &event.sender, at, NEVER);
                let key = ["msc4354_sticky_key", "sticky_key"];
                let key = key.into_iter().find_map(|key| content[key].as_str());
                self.moves.push(Move {
                    at,
                    user: event.sender,
                    device: key.unwrap_or_default().to_owned(),
                    until: there.map(|member| member.until),
                });
            }
            _ => return false,
        }
        self.moves.sort_by_key(|one| one.at);
        true
    }

    /// Has the calls among `messages` say how they went, as of `now`.
    pub fn tell(&self, messages: &mut [Message], now: i64) {
        for message in messages {
            let MessageKind::Call(call) = &mut message.kind else {
                continue;
            };
            let started = message.event_id.as_deref();
            let started = started.and_then(|id| {
                let id = <&matrix_sdk::ruma::EventId>::try_from(id).ok()?;
                Some((id, self.started.get(id)?))
            });
            if let Some((id, started)) = started {
                let course = match &started.call {
                    Some(call) => self.direct(call, started),
                    None => self.through_servers(id.as_str(), started),
                };
                call.outcome = course.outcome(started.at, now);
                message.body = call.text(message.own);
            }
        }
    }

    fn direct(&self, call: &str, started: &Started) -> CallCourse {
        let Some(direct) = self.direct.get(call) else {
            return CallCourse::default();
        };
        let mut course = direct.course;
        // Older clients have no other way to decline.
        let first = direct.hung_up.iter().min_by_key(|(_, at)| *at);
        course.declined |= first.is_some_and(|(user, _)| *user != started.by);
        course
    }

    /// The call of a room, from when it rang to when it rang next: they talk
    /// while two people are there.
    fn through_servers(&self, notice: &str, started: &Started) -> CallCourse {
        let mut course = CallCourse {
            declined: self.two && self.declined.contains(notice),
            ..Default::default()
        };
        let others = self.started.values().filter(|one| one.call.is_none());
        let next = others.map(|one| one.at).filter(|at| *at > started.at).min();
        let next = next.unwrap_or(NEVER);
        let mut there: HashMap<(&OwnedUserId, &str), i64> = HashMap::new();
        let mut moves = self.moves.iter().peekable();
        while let Some(one) = moves.next_if(|one| one.at <= started.at) {
            one.of(&mut there);
        }
        there.retain(|_, until| *until > started.at);
        // Who calls is there, also where that was not loaded.
        if !there.keys().any(|(user, _)| **user == started.by) {
            there.insert((&started.by, UNSEEN), NEVER);
        }
        if people(&there) > 1 {
            course.taken_at(started.at);
        }
        for one in moves.take_while(|one| one.at < next) {
            one.of(&mut there);
            if one.user == started.by {
                there.remove(&(&started.by, UNSEEN));
            }
            if people(&there) > 1 {
                course.taken_at(one.at);
                // Whoever was gone is back.
                course.over = None;
            } else if course.taken.is_some() || there.is_empty() {
                course.over_at(one.at);
            }
        }
        course
    }
}

impl Move {
    fn of<'a>(&'a self, there: &mut HashMap<(&'a OwnedUserId, &'a str), i64>) {
        let device = (&self.user, self.device.as_str());
        match self.until {
            Some(until) => there.insert(device, until),
            None => there.remove(&device),
        };
    }
}

fn people(there: &HashMap<(&OwnedUserId, &str), i64>) -> usize {
    let users: HashSet<_> = there.keys().map(|(user, _)| user).collect();
    users.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ANN: &str = "@ann:example.org";
    const BOB: &str = "@bob:example.org";
    const CAT: &str = "@cat:example.org";

    #[derive(Default)]
    struct Room {
        records: Records,
        events: usize,
    }

    impl Room {
        fn of(people: usize) -> Self {
            Self {
                records: Records::new(people == 2),
                events: 0,
            }
        }

        fn event(&mut self, sender: &str, at: i64, kind: &str, content: Value) -> String {
            self.events += 1;
            let id = format!("${}", self.events);
            let mut event = json!({
                "type": kind, "event_id": id, "sender": sender,
                "origin_server_ts": at, "content": content,
            });
            if kind == presence::MEMBER {
                event["state_key"] = json!(format!("_{sender}_DEV"));
            }
            let raw = Raw::from_json_string(event.to_string()).unwrap();
            assert!(self.records.learn(&raw));
            assert!(!self.records.learn(&raw), "it may sync again");
            id
        }

        fn direct(&mut self, sender: &str, at: i64, kind: &str) -> String {
            let sdp = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
            let content = json!({ "call_id": "c", "version": "1", "offer": { "sdp": sdp } });
            self.event(sender, at, kind, content)
        }

        fn rings(&mut self, sender: &str, at: i64) -> String {
            let content = json!({ "notification_type": "ring", "m.call.intent": "video" });
            self.event(sender, at, rtc::NOTICE, content)
        }

        fn comes(&mut self, sender: &str, at: i64) {
            let content = json!({
                "application": "m.call", "call_id": "", "device_id": "DEV",
                "scope": "m.room", "expires": 14_400_000,
            });
            self.event(sender, at, presence::MEMBER, content);
        }

        fn goes(&mut self, sender: &str, at: i64) {
            self.event(sender, at, presence::MEMBER, json!({}));
        }

        fn says(&self, id: &str, video: bool, now: i64) -> String {
            let mut message = Message::text(id, ANN, "", 0);
            message.event_id = Some(id.to_owned());
            let outcome = CallOutcome::Unknown;
            message.kind = MessageKind::Call(CallRecord { video, outcome });
            let mut messages = [message];
            self.records.tell(&mut messages, now);
            messages[0].body.clone()
        }
    }

    #[test]
    fn a_call_between_two_devices_says_how_it_went() {
        let mut room = Room::of(2);
        // What came later may be loaded first.
        room.direct(BOB, 65_000, "m.call.hangup");
        room.direct(ANN, 5_000, "m.call.answer");
        let id = room.direct(ANN, 1_000, legacy::INVITE);
        assert_eq!(room.says(&id, false, 70_000), "Voice call, 1:00");

        let mut room = Room::of(2);
        let id = room.direct(ANN, 1_000, legacy::INVITE);
        assert_eq!(room.says(&id, false, 2_000), "Voice call");
        assert_eq!(room.says(&id, false, 100_000), "Missed call");
        room.direct(ANN, 20_000, "m.call.hangup");
        assert_eq!(room.says(&id, false, 21_000), "Missed call");

        for word in ["m.call.reject", "m.call.hangup"] {
            let mut room = Room::of(2);
            let id = room.direct(ANN, 1_000, legacy::INVITE);
            room.direct(BOB, 4_000, word);
            assert_eq!(room.says(&id, false, 5_000), "Declined call");
        }
    }

    #[test]
    fn a_call_through_servers_says_how_it_went() {
        let mut room = Room::of(2);
        room.comes(ANN, 1_000);
        let first = room.rings(ANN, 1_100);
        room.comes(BOB, 11_000);
        room.goes(BOB, 71_000);
        room.goes(ANN, 72_000);
        // The next one is not about the first.
        room.comes(ANN, 200_000);
        let missed = room.rings(ANN, 200_100);
        room.goes(ANN, 230_000);
        room.comes(ANN, 300_000);
        let declined = room.rings(ANN, 300_100);
        let of = json!({ "m.relates_to": { "rel_type": "m.reference", "event_id": declined } });
        room.event(BOB, 303_000, rtc::DECLINE, of);
        room.goes(ANN, 304_000);
        assert_eq!(room.says(&first, true, 400_000), "Video call, 1:00");
        assert_eq!(room.says(&missed, true, 231_000), "Missed video call");
        assert_eq!(room.says(&declined, true, 400_000), "Declined video call");
    }

    #[test]
    fn a_group_talks_for_as_long_as_two_are_there() {
        let mut room = Room::of(3);
        // That Ann came is not loaded.
        let id = room.rings(ANN, 1_000);
        let of = json!({ "m.relates_to": { "rel_type": "m.reference", "event_id": id } });
        room.event(CAT, 2_000, rtc::DECLINE, of);
        assert_eq!(room.says(&id, true, 3_000), "Video call");
        room.comes(BOB, 10_000);
        room.goes(ANN, 20_000);
        room.comes(CAT, 25_000);
        assert_eq!(room.says(&id, true, 26_000), "Video call");
        room.goes(BOB, 40_000);
        room.goes(CAT, 90_000);
        assert_eq!(room.says(&id, true, 95_000), "Video call, 0:30");
    }

    #[test]
    fn who_crashed_long_ago_did_not_take_the_call() {
        let mut room = Room::of(2);
        room.comes(BOB, 0);
        let at = 20_000_000;
        room.comes(ANN, at);
        let id = room.rings(ANN, at + 100);
        room.goes(ANN, at + 30_000);
        assert_eq!(room.says(&id, true, at + 31_000), "Missed video call");
    }

    #[test]
    fn those_with_sticky_events_took_it_too() {
        let mut room = Room::of(2);
        room.comes(ANN, 1_000);
        let id = room.rings(ANN, 1_100);
        let member = |membership: &str| {
            json!({
                "application": { "type": "m.call" }, "slot_id": rtc::SLOT,
                "msc4354_sticky_key": "k",
                "member": {
                    "user_id": BOB, "device_id": "DEV", "id": "x", "membership": membership,
                },
            })
        };
        room.event(BOB, 5_000, "m.rtc.member", member("join"));
        room.event(BOB, 25_000, "m.rtc.member", member("leave"));
        assert_eq!(room.says(&id, true, 26_000), "Video call, 0:20");
    }
}
