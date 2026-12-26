// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Calls between two whose devices connect to each other (`m.call.*`, VoIP
//! version 1): what to tell the room and the UI as things happen. It does
//! nothing itself, so it can be tested; [`super`] carries it out.

use std::collections::{BTreeMap, HashMap};

use caelum_core::{
    CallDescription, CallEnd, CallEvent, CallId, ConversationId, IceCandidate, IceServer,
    IncomingCall, SCREEN_STREAM, SdpKind,
};
use matrix_sdk::ruma::{OwnedRoomId, OwnedUserId, RoomId, UserId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub(super) const INVITE: &str = "m.call.invite";
const ANSWER: &str = "m.call.answer";
const CANDIDATES: &str = "m.call.candidates";
const SELECT: &str = "m.call.select_answer";
const REJECT: &str = "m.call.reject";
const HANGUP: &str = "m.call.hangup";
const NEGOTIATE: &str = "m.call.negotiate";
const STREAMS: &str = "m.call.sdp_stream_metadata_changed";
/// The same from before it was in the specification.
const STREAMS_BEFORE: &str = "org.matrix.call.sdp_stream_metadata_changed";

/// How long the other side rings, in milliseconds.
const LIFETIME: i64 = 90_000;
/// How long addresses are collected to go out together, after the invitation
/// and after the answer.
const COLLECT_CALLING: i64 = 2_000;
const COLLECT_ANSWERED: i64 = 500;

/// What one side sends in a stream of its own.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct StreamInfo {
    #[serde(default)]
    purpose: String,
    #[serde(default)]
    audio_muted: bool,
    #[serde(default)]
    video_muted: bool,
}

type Streams = BTreeMap<String, StreamInfo>;

/// What a stream is for: the user's own sound and pictures, or their screen.
const USER: &str = "m.usermedia";
const SCREEN: &str = "m.screenshare";

#[derive(Clone, Debug, Default, Deserialize)]
struct Description {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    sdp: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Candidate {
    #[serde(default)]
    candidate: String,
    sdp_mid: Option<String>,
    #[serde(rename = "sdpMLineIndex")]
    line: Option<u32>,
}

/// The content of any of the events; each has some of this.
#[derive(Clone, Debug, Deserialize)]
struct Content {
    call_id: String,
    party_id: Option<String>,
    version: Option<Value>,
    lifetime: Option<i64>,
    invitee: Option<String>,
    offer: Option<Description>,
    answer: Option<Description>,
    description: Option<Description>,
    #[serde(default)]
    candidates: Vec<Candidate>,
    selected_party_id: Option<String>,
    reason: Option<String>,
    sdp_stream_metadata: Option<Streams>,
    #[serde(rename = "org.matrix.msc3077.sdp_stream_metadata")]
    streams_before: Option<Streams>,
}

impl Content {
    fn streams(&self) -> Option<&Streams> {
        self.sdp_stream_metadata
            .as_ref()
            .or(self.streams_before.as_ref())
    }
}

/// An event about a call, as it came from a room.
#[derive(Clone, Debug)]
pub(super) struct Told {
    pub room: OwnedRoomId,
    pub sender: OwnedUserId,
    /// The sender's name.
    pub name: String,
    pub kind: String,
    pub content: Value,
    /// How long ago it was sent, in milliseconds.
    pub age: i64,
    /// The room is one where a call to anyone in it may ring: a chat
    /// between two.
    pub rings: bool,
}

/// What is to be done.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Do {
    Tell(CallEvent),
    Send {
        call: CallId,
        room: OwnedRoomId,
        kind: &'static str,
        content: Value,
    },
    /// Ask the server how to connect, answered by [`Calls::servers`].
    Servers(CallId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// The user calls; nobody was told yet.
    Preparing,
    /// They ring until then.
    Calling {
        until: i64,
    },
    /// This device rings until then.
    Ringing {
        until: i64,
    },
    /// The user took the call, and the answer is being made.
    Accepted,
    On,
}

struct Call {
    room: OwnedRoomId,
    stage: Stage,
    /// The other side called.
    incoming: bool,
    /// Who it is with, once known.
    peer: Option<OwnedUserId>,
    /// Who the invitation is for, where the room has more than two.
    invitee: Option<OwnedUserId>,
    /// The device that answered or called; `Some(None)` where it does not
    /// say (version 0).
    party: Option<Option<String>>,
    /// They speak version 1.
    modern: bool,
    /// The offer of an incoming call.
    offer: Option<String>,
    /// Addresses of devices that may be the one to answer.
    found: HashMap<Option<String>, Vec<IceCandidate>>,
    own: Vec<Value>,
    own_due: Option<i64>,
    sound: bool,
    pictures: bool,
    screen: bool,
    /// The names of the streams this side sends.
    streams: Vec<String>,
    /// The other side tells its streams apart, so it can take a screen
    /// beside the camera's pictures.
    takes_screen: bool,
}

impl Call {
    fn new(room: OwnedRoomId, stage: Stage, pictures: bool) -> Self {
        Self {
            room,
            incoming: matches!(stage, Stage::Ringing { .. }),
            stage,
            peer: None,
            invitee: None,
            party: None,
            modern: true,
            offer: None,
            found: HashMap::new(),
            own: Vec::new(),
            own_due: None,
            sound: true,
            pictures,
            screen: false,
            streams: Vec::new(),
            takes_screen: false,
        }
    }

    fn streams(&self) -> Value {
        // Without a stream of its own, it takes the camera's place.
        let apart = self.streams.iter().any(|name| name == SCREEN_STREAM);
        let info = |name: &String| match name == SCREEN_STREAM {
            // Its sound is in the user's own.
            true => StreamInfo {
                purpose: SCREEN.into(),
                audio_muted: true,
                video_muted: !self.screen,
            },
            false => StreamInfo {
                purpose: USER.into(),
                audio_muted: !self.sound,
                video_muted: !(self.pictures || self.screen && !apart),
            },
        };
        json!(
            self.streams
                .iter()
                .map(|stream| (stream.clone(), info(stream)))
                .collect::<Streams>()
        )
    }
}

/// The streams a description names (`a=msid:stream track`).
fn stream_names(sdp: &str) -> Vec<String> {
    let mut names: Vec<String> = sdp
        .lines()
        .filter_map(|line| line.trim().strip_prefix("a=msid:"))
        .filter_map(|rest| rest.split_whitespace().next())
        .filter(|name| *name != "-")
        .map(ToOwned::to_owned)
        .collect();
    names.sort();
    names.dedup();
    names
}

/// A description of the other side's with the streams that show its screen
/// called what the calls know them by.
fn name_screens(sdp: &str, streams: Option<&Streams>) -> String {
    let screens: Vec<&str> = streams
        .into_iter()
        .flatten()
        .filter(|(_, info)| info.purpose == SCREEN)
        .map(|(name, _)| name.as_str())
        .collect();
    let named = |line: &str| {
        // `a=msid:stream track`, or `a=ssrc:1 msid:stream track`.
        let (before, rest) = line.split_once("msid:")?;
        let (stream, track) = rest.split_once(' ')?;
        let is_screen = before.starts_with("a=") && screens.contains(&stream);
        is_screen.then(|| format!("{before}msid:{SCREEN_STREAM} {track}"))
    };
    sdp.split_inclusive('\n')
        .map(|line| named(line).unwrap_or_else(|| line.to_owned()))
        .collect()
}

/// Whether a description has pictures.
pub(super) fn has_pictures(sdp: &str) -> bool {
    sdp.lines().any(|line| {
        line.strip_prefix("m=video ")
            .is_some_and(|rest| !rest.starts_with("0 "))
    })
}

/// The calls of an account.
pub(super) struct Calls {
    own: OwnedUserId,
    /// What this device calls itself in calls.
    party: String,
    calls: HashMap<CallId, Call>,
    /// Those that are over: what still comes about them means nothing.
    over: Vec<CallId>,
    todo: Vec<Do>,
}

impl Calls {
    pub fn new(own: OwnedUserId, party: String) -> Self {
        Self {
            own,
            party,
            calls: HashMap::new(),
            over: Vec::new(),
            todo: Vec::new(),
        }
    }

    /// What is to be done now.
    pub fn take(&mut self) -> Vec<Do> {
        std::mem::take(&mut self.todo)
    }

    pub fn ids(&self) -> Vec<CallId> {
        self.calls.keys().cloned().collect()
    }

    /// The rooms of the calls that ring here.
    pub fn ringing(&self) -> impl Iterator<Item = &RoomId> {
        let rings = |call: &&Call| matches!(call.stage, Stage::Ringing { .. });
        self.calls.values().filter(rings).map(|call| &*call.room)
    }

    /// The app is about to close. What rings goes on on other devices.
    pub fn leave(&mut self, id: &CallId) {
        let stage = self.calls.get(id).map(|call| call.stage);
        if !matches!(stage, Some(Stage::Ringing { .. })) {
            self.hang_up(id, false);
        }
    }

    /// The rooms of the calls there are.
    pub fn rooms(&self) -> impl Iterator<Item = &RoomId> {
        self.calls.values().map(|call| &*call.room)
    }

    /// Whether an event is about a call whose invitation did not come.
    pub fn misses_invite(&self, kind: &str, content: &Value) -> bool {
        let id = content["call_id"].as_str().unwrap_or_default();
        let id = CallId(id.to_owned());
        kind != INVITE && !self.calls.contains_key(&id) && !self.over.contains(&id)
    }

    fn tell(&mut self, told: CallEvent) {
        self.todo.push(Do::Tell(told));
    }

    /// Sends an event of a call, with what all of them say.
    fn send(&mut self, id: &CallId, kind: &'static str, mut content: Value) {
        let Some(call) = self.calls.get(id) else {
            return;
        };
        content["call_id"] = json!(id.0);
        if call.modern {
            content["version"] = json!("1");
            content["party_id"] = json!(self.party);
        } else {
            content["version"] = json!(0);
        }
        self.todo.push(Do::Send {
            call: id.clone(),
            room: call.room.clone(),
            kind,
            content,
        });
    }

    fn end(&mut self, id: &CallId, reason: CallEnd) {
        self.forget(id);
        self.tell(CallEvent::Ended {
            call: id.clone(),
            reason,
        });
    }

    fn forget(&mut self, id: &CallId) {
        self.calls.remove(id);
        if self.over.len() > 100 {
            self.over.drain(..50);
        }
        self.over.push(id.clone());
    }

    /// The user calls. `invitee` is whom, where the room has more people.
    pub fn start(
        &mut self,
        id: CallId,
        room: OwnedRoomId,
        invitee: Option<OwnedUserId>,
        video: bool,
    ) {
        let mut call = Call::new(room, Stage::Preparing, video);
        call.invitee = invitee;
        self.calls.insert(id.clone(), call);
        self.todo.push(Do::Servers(id));
    }

    pub fn accept(&mut self, id: &CallId) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        if matches!(call.stage, Stage::Ringing { .. }) {
            call.stage = Stage::Accepted;
            self.todo.push(Do::Servers(id.clone()));
        }
    }

    /// The server's answer to [`Do::Servers`].
    pub fn servers(&mut self, id: &CallId, servers: Vec<IceServer>) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let offer = call.offer.take();
        let party = call.party.clone().unwrap_or_default();
        let found = call.found.remove(&party).unwrap_or_default();
        self.tell(CallEvent::Connect {
            call: id.clone(),
            servers,
        });
        if self.calls[id].takes_screen {
            self.tell(CallEvent::TakesScreen(id.clone()));
        }
        if let Some(sdp) = offer {
            let kind = SdpKind::Offer;
            self.tell(CallEvent::Described {
                call: id.clone(),
                description: CallDescription { kind, sdp },
            });
        }
        if !found.is_empty() {
            self.tell(CallEvent::Candidates {
                call: id.clone(),
                candidates: found,
            });
        }
    }

    pub fn decline(&mut self, id: &CallId) {
        let Some(call) = self.calls.get(id) else {
            return;
        };
        let kind = if call.modern { REJECT } else { HANGUP };
        self.send(id, kind, json!({}));
        self.forget(id);
    }

    pub fn hang_up(&mut self, id: &CallId, failed: bool) {
        let Some(call) = self.calls.get(id) else {
            return;
        };
        match call.stage {
            // Nobody heard of it.
            Stage::Preparing => {}
            Stage::Ringing { .. } => return self.decline(id),
            _ => {
                let reason = if failed { "ice_failed" } else { "user_hangup" };
                self.send(id, HANGUP, json!({ "reason": reason }));
            }
        }
        self.forget(id);
    }

    /// What this side offers or answers.
    pub fn describe(&mut self, id: &CallId, description: CallDescription, now: i64) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        call.streams = stream_names(&description.sdp);
        let streams = call.streams();
        let kind = match description.kind {
            SdpKind::Offer => "offer",
            SdpKind::Answer => "answer",
        };
        let sdp = json!({ "type": kind, "sdp": description.sdp });
        let with_streams = |mut content: Value| {
            content["sdp_stream_metadata"] = streams.clone();
            content["org.matrix.msc3077.sdp_stream_metadata"] = streams.clone();
            content
        };
        match (call.stage, description.kind) {
            (Stage::Preparing, SdpKind::Offer) => {
                call.stage = Stage::Calling {
                    until: now + LIFETIME,
                };
                call.own_due = Some(now + COLLECT_CALLING);
                let mut content = json!({ "offer": sdp, "lifetime": LIFETIME });
                if let Some(user) = &call.invitee {
                    content["invitee"] = json!(user);
                }
                self.send(id, INVITE, with_streams(content));
            }
            (Stage::Accepted, SdpKind::Answer) => {
                call.stage = Stage::On;
                call.own_due = Some(now + COLLECT_ANSWERED);
                self.send(id, ANSWER, with_streams(json!({ "answer": sdp })));
            }
            (Stage::On, _) if call.modern => {
                let content = json!({ "description": sdp, "lifetime": LIFETIME });
                self.send(id, NEGOTIATE, with_streams(content));
            }
            _ => log::warn!("call: a description at the wrong time"),
        }
    }

    pub fn add_candidates(
        &mut self,
        id: &CallId,
        candidates: Vec<IceCandidate>,
        last: bool,
        now: i64,
    ) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let line = |one: IceCandidate| {
            let mut content = json!({ "candidate": one.candidate });
            if let Some(mid) = one.mid {
                content["sdpMid"] = json!(mid);
            }
            if let Some(line) = one.line {
                content["sdpMLineIndex"] = json!(line);
            }
            content
        };
        call.own.extend(candidates.into_iter().map(line));
        if last {
            // Nothing is left to wait for.
            if call.modern {
                call.own.push(json!({ "candidate": "" }));
            }
            call.own_due = Some(now);
        } else if call.own_due.is_none() {
            call.own_due = Some(now + COLLECT_ANSWERED);
        }
    }

    /// Whether the microphone and the camera are on now, and a screen is
    /// shared.
    pub fn set_sending(&mut self, id: &CallId, sound: bool, pictures: bool, screen: bool) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let sends = (sound, pictures, screen);
        if (call.sound, call.pictures, call.screen) == sends {
            return;
        }
        (call.sound, call.pictures, call.screen) = sends;
        let told = matches!(call.stage, Stage::Calling { .. } | Stage::On);
        if told && call.modern && !call.streams.is_empty() {
            let streams = call.streams();
            self.send(
                id,
                STREAMS,
                json!({
                    "sdp_stream_metadata": streams,
                    "org.matrix.msc3077.sdp_stream_metadata": streams,
                }),
            );
        }
    }

    /// An event could not be sent.
    pub fn send_failed(&mut self, id: &CallId, kind: &str, why: String) {
        // The others are not worth ending a call for.
        if self.calls.contains_key(id) && matches!(kind, INVITE | ANSWER) {
            self.end(id, CallEnd::Failed(why));
        }
    }

    /// When something is to be done without anything happening.
    pub fn deadline(&self) -> Option<i64> {
        let until = |call: &Call| match call.stage {
            Stage::Calling { until } | Stage::Ringing { until } => Some(until),
            _ => None,
        };
        let sends = |call: &Call| call.own_due.filter(|_| !call.own.is_empty());
        self.calls
            .values()
            .flat_map(|call| [until(call), sends(call)])
            .flatten()
            .min()
    }

    pub fn on_time(&mut self, now: i64) {
        let ids: Vec<CallId> = self.calls.keys().cloned().collect();
        for id in ids {
            let call = self.calls.get_mut(&id).expect("none was removed");
            if call.own_due.is_some_and(|due| due <= now) {
                call.own_due = None;
                let own = std::mem::take(&mut call.own);
                if !own.is_empty() {
                    self.send(&id, CANDIDATES, json!({ "candidates": own }));
                }
            }
            match self.calls[&id].stage {
                Stage::Calling { until } if until <= now => {
                    self.send(&id, HANGUP, json!({ "reason": "invite_timeout" }));
                    self.end(&id, CallEnd::NoAnswer);
                }
                Stage::Ringing { until } if until <= now => self.end(&id, CallEnd::Missed),
                _ => {}
            }
        }
    }

    /// An event about a call came. They are to come in order.
    pub fn told(&mut self, told: Told, now: i64) {
        let content: Content = match serde_json::from_value(told.content.clone()) {
            Ok(content) => content,
            Err(e) => {
                log::debug!("call: an event of kind {} makes no sense: {e}", told.kind);
                return;
            }
        };
        let id = CallId(content.call_id.clone());
        let mine = told.sender == self.own;
        if told.kind == INVITE {
            if !mine {
                self.invited(id, &told, content, now);
            }
            return;
        }
        let Some(call) = self.calls.get(&id).filter(|call| call.room == told.room) else {
            return;
        };
        if mine {
            // Another device of the user, or this one before Anemo started
            // again: what this run sent changed the call already.
            let took = matches!(&*told.kind, ANSWER | REJECT | HANGUP);
            if took && matches!(call.stage, Stage::Ringing { .. }) {
                self.end(&id, CallEnd::Elsewhere);
            }
            return;
        }
        if call.peer.as_ref().is_some_and(|peer| *peer != told.sender)
            || call.invitee.as_ref().is_some_and(|i| *i != told.sender)
        {
            return;
        }
        match &*told.kind {
            ANSWER => self.answered(&id, &told.sender, content),
            CANDIDATES => self.found(&id, content),
            SELECT => {
                let other = content.selected_party_id.as_deref() != Some(&*self.party);
                let ringing = matches!(call.stage, Stage::Ringing { .. });
                if call.incoming && (other || ringing) {
                    self.end(&id, CallEnd::Elsewhere);
                }
            }
            REJECT => {
                if matches!(call.stage, Stage::Calling { .. }) {
                    self.end(&id, CallEnd::Declined);
                }
            }
            HANGUP => self.hung_up(&id, content),
            NEGOTIATE if self.is_with(&id, &content.party_id) => {
                if let Some(description) = content.description.clone() {
                    self.describe_theirs(&id, &content, description);
                }
            }
            STREAMS | STREAMS_BEFORE if self.is_with(&id, &content.party_id) => {
                self.sending(&id, &content);
            }
            _ => {}
        }
    }

    /// Whether it comes from the device the call is with.
    fn is_with(&self, id: &CallId, party: &Option<String>) -> bool {
        self.calls
            .get(id)
            .and_then(|call| call.party.as_ref())
            .is_some_and(|with| with == party)
    }

    fn invited(&mut self, id: CallId, told: &Told, content: Content, now: i64) {
        if self.calls.contains_key(&id) || self.over.contains(&id) {
            return;
        }
        let left = content.lifetime.unwrap_or(LIFETIME).min(5 * 60_000) - told.age.max(0);
        let for_me = match &content.invitee {
            Some(user) => *user == self.own,
            None => told.rings,
        };
        let Some(offer) = content.offer.as_ref().filter(|_| left > 0 && for_me) else {
            return;
        };
        // Both call each other: the lesser of the two goes on, and the
        // other is given up without a word to the user.
        let own = self.calls.iter().find(|(_, call)| {
            call.room == told.room && matches!(call.stage, Stage::Preparing | Stage::Calling { .. })
        });
        let mut replaces = None;
        if let Some((own, call)) = own {
            if call.stage != Stage::Preparing && own.0 <= id.0 {
                self.over.push(id);
                return;
            }
            let own = own.clone();
            if self.calls[&own].stage != Stage::Preparing {
                self.send(&own, HANGUP, json!({ "reason": "replaced" }));
            }
            self.forget(&own);
            replaces = Some(own);
        }
        let mut call = Call::new(
            told.room.clone(),
            Stage::Ringing { until: now + left },
            false,
        );
        call.peer = Some(told.sender.clone());
        call.party = Some(content.party_id.clone());
        // Zero is a number, all others are strings.
        call.modern = content.version.as_ref().is_some_and(Value::is_string);
        call.offer = Some(name_screens(&offer.sdp, content.streams()));
        call.takes_screen = call.modern && content.streams().is_some();
        let shows = content
            .streams()
            .is_none_or(|streams| streams.is_empty() || streams.values().any(|s| !s.video_muted));
        self.calls.insert(id.clone(), call);
        self.tell(CallEvent::Incoming(IncomingCall {
            call: id.clone(),
            conversation: ConversationId(told.room.to_string()),
            from: told.name.clone(),
            video: has_pictures(&offer.sdp) && shows,
            group: false,
            replaces,
        }));
        self.sending(&id, &content);
    }

    fn answered(&mut self, id: &CallId, by: &UserId, content: Content) {
        let Some(answer) = content.answer.clone() else {
            return;
        };
        let call = self.calls.get_mut(id).expect("the call was found");
        // The first to answer has the call.
        if !matches!(call.stage, Stage::Calling { .. }) {
            return;
        }
        call.stage = Stage::On;
        call.peer = Some(by.to_owned());
        call.party = Some(content.party_id.clone());
        call.modern = content.version.as_ref().is_some_and(Value::is_string);
        let takes_screen = call.modern && content.streams().is_some();
        let found = call.found.remove(&content.party_id).unwrap_or_default();
        call.found.clear();
        if call.modern
            && let Some(party) = &content.party_id
        {
            self.send(id, SELECT, json!({ "selected_party_id": party }));
        }
        self.describe_theirs(
            id,
            &content,
            Description {
                kind: "answer".into(),
                ..answer
            },
        );
        if takes_screen {
            self.tell(CallEvent::TakesScreen(id.clone()));
        }
        if !found.is_empty() {
            self.tell(CallEvent::Candidates {
                call: id.clone(),
                candidates: found,
            });
        }
    }

    fn describe_theirs(&mut self, id: &CallId, content: &Content, description: Description) {
        let kind = match &*description.kind {
            "offer" => SdpKind::Offer,
            "answer" => SdpKind::Answer,
            _ => return,
        };
        self.tell(CallEvent::Described {
            call: id.clone(),
            description: CallDescription {
                kind,
                sdp: name_screens(&description.sdp, content.streams()),
            },
        });
        self.sending(id, content);
    }

    fn sending(&mut self, id: &CallId, content: &Content) {
        let Some(streams) = content.streams().filter(|s| !s.is_empty()) else {
            return;
        };
        let sound = streams.values().any(|s| !s.audio_muted);
        let shows = |screen: bool| {
            let mut of = streams.values();
            of.any(|s| (s.purpose == SCREEN) == screen && !s.video_muted)
        };
        let (pictures, screen) = (shows(false), shows(true));
        self.tell(CallEvent::Sending {
            call: id.clone(),
            sound,
            pictures,
            screen,
        });
    }

    fn found(&mut self, id: &CallId, content: Content) {
        let call = self.calls.get_mut(id).expect("the call was found");
        let found = content
            .candidates
            .into_iter()
            .filter(|one| !one.candidate.is_empty())
            .map(|one| IceCandidate {
                candidate: one.candidate,
                mid: one.sdp_mid,
                line: one.line,
            });
        let connecting = match call.stage {
            Stage::On => true,
            // Until the servers are known the UI is not told of the call.
            Stage::Accepted => call.offer.is_none(),
            _ => false,
        };
        if !connecting {
            call.found
                .entry(content.party_id)
                .or_default()
                .extend(found.take(100));
        } else if call.party.as_ref() == Some(&content.party_id) {
            let found: Vec<_> = found.collect();
            if !found.is_empty() {
                self.tell(CallEvent::Candidates {
                    call: id.clone(),
                    candidates: found,
                });
            }
        }
    }

    fn hung_up(&mut self, id: &CallId, content: Content) {
        let call = &self.calls[id];
        let busy = content.reason.as_deref() == Some("user_busy");
        let reason = match call.stage {
            Stage::Preparing => return,
            Stage::Calling { .. } if busy => CallEnd::Busy,
            Stage::Calling { .. } => CallEnd::Declined,
            Stage::Ringing { .. } => CallEnd::Missed,
            Stage::Accepted | Stage::On => {
                if call.party.as_ref() != Some(&content.party_id) {
                    return;
                }
                CallEnd::HungUp
            }
        };
        self.end(id, reason);
    }

    /// Someone left the room, which ends the calls with them.
    pub fn left(&mut self, room: &RoomId, user: &UserId) {
        let with: Vec<CallId> = self
            .calls
            .iter()
            .filter(|(_, call)| {
                let who = call.peer.as_deref().or(call.invitee.as_deref());
                call.room == *room && (who == Some(user) || *user == *self.own)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in with {
            self.end(&id, CallEnd::HungUp);
        }
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{room_id, user_id};

    use super::*;

    const OFFER: &str = "v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=msid:caelum sound\r\n";
    const VIDEO: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=msid:cam pictures\r\n";

    /// Two people, or three devices, whose events reach all of them.
    struct Room {
        sides: Vec<Calls>,
        now: i64,
        news: Vec<Vec<CallEvent>>,
        /// The kinds of the events there were, and who sent them.
        sent: Vec<(usize, &'static str)>,
        events: Vec<Told>,
    }

    impl Room {
        fn new(devices: &[(&str, &str)]) -> Self {
            let calls = |(user, device): &(&str, &str)| {
                Calls::new(UserId::parse(*user).unwrap(), (*device).to_owned())
            };
            Self {
                sides: devices.iter().map(calls).collect(),
                now: 1000,
                news: vec![Vec::new(); devices.len()],
                sent: Vec::new(),
                events: Vec::new(),
            }
        }

        fn two() -> Self {
            Self::new(&[("@ann:x.org", "ANN"), ("@bob:x.org", "BOB")])
        }

        /// Carries events until nothing is left to do.
        fn settle(&mut self) {
            loop {
                let mut events = Vec::new();
                for (side, calls) in self.sides.iter_mut().enumerate() {
                    for todo in calls.take() {
                        match todo {
                            Do::Tell(news) => self.news[side].push(news),
                            Do::Servers(id) => calls.servers(&id, Vec::new()),
                            Do::Send {
                                room,
                                kind,
                                content,
                                ..
                            } => {
                                self.sent.push((side, kind));
                                events.push(Told {
                                    room,
                                    sender: calls.own.clone(),
                                    name: calls.own.localpart().to_owned(),
                                    kind: kind.to_owned(),
                                    content,
                                    age: 10,
                                    rings: true,
                                });
                            }
                        }
                    }
                }
                if events.is_empty() && self.sides.iter().all(|s| s.todo.is_empty()) {
                    return;
                }
                for event in &events {
                    for calls in &mut self.sides {
                        calls.told(event.clone(), self.now);
                    }
                }
                self.events.extend(events);
            }
        }

        fn wait(&mut self, ms: i64) {
            self.now += ms;
            for calls in &mut self.sides {
                calls.on_time(self.now);
            }
            self.settle();
        }

        fn news(&mut self, side: usize) -> Vec<CallEvent> {
            std::mem::take(&mut self.news[side])
        }

        fn call(&mut self, side: usize, id: &str) -> CallId {
            let id = CallId(id.into());
            let room = room_id!("!r:x.org").to_owned();
            self.sides[side].start(id.clone(), room, None, false);
            self.settle();
            self.describe(side, &id, SdpKind::Offer, OFFER);
            id
        }

        fn describe(&mut self, side: usize, id: &CallId, kind: SdpKind, sdp: &str) {
            let sdp = sdp.to_owned();
            self.sides[side].describe(id, CallDescription { kind, sdp }, self.now);
            self.settle();
        }

        fn found(&mut self, side: usize, id: &CallId, candidate: &str) {
            let one = IceCandidate {
                candidate: candidate.into(),
                mid: Some("0".into()),
                line: Some(0),
            };
            self.sides[side].add_candidates(id, vec![one], false, self.now);
            self.settle();
        }
    }

    fn described(news: &[CallEvent]) -> Vec<(SdpKind, &str)> {
        news.iter()
            .filter_map(|n| match n {
                CallEvent::Described { description: d, .. } => Some((d.kind, &*d.sdp)),
                _ => None,
            })
            .collect()
    }

    fn candidates(news: &[CallEvent]) -> Vec<&str> {
        news.iter()
            .filter_map(|n| match n {
                CallEvent::Candidates {
                    candidates: found, ..
                } => Some(found),
                _ => None,
            })
            .flatten()
            .map(|c| &*c.candidate)
            .collect()
    }

    #[test]
    fn a_call_is_answered_and_ended() {
        let mut room = Room::two();
        let id = room.call(0, "a");
        assert_eq!(
            room.news(0),
            [CallEvent::Connect {
                call: id.clone(),
                servers: Vec::new()
            }]
        );
        room.found(0, &id, "candidate:1");
        room.found(0, &id, "candidate:2");
        room.wait(2000);
        let news = room.news(1);
        assert!(matches!(&news[0], CallEvent::Incoming(call)
            if call.call == id && call.from == "ann" && !call.video && call.replaces.is_none()));
        assert_eq!(candidates(&news), [""; 0], "not before the call is taken");

        room.sides[1].accept(&id);
        room.settle();
        let news = room.news(1);
        assert_eq!(
            news[0],
            CallEvent::Connect {
                call: id.clone(),
                servers: Vec::new()
            }
        );
        assert_eq!(described(&news), [(SdpKind::Offer, OFFER)]);
        assert_eq!(candidates(&news), ["candidate:1", "candidate:2"]);
        room.describe(1, &id, SdpKind::Answer, OFFER);
        room.found(1, &id, "candidate:3");
        room.wait(500);
        let news = room.news(0);
        assert_eq!(described(&news), [(SdpKind::Answer, OFFER)]);
        assert_eq!(candidates(&news), ["candidate:3"]);
        assert_eq!(
            room.sent,
            [
                (0, INVITE),
                (0, CANDIDATES),
                (1, ANSWER),
                (0, SELECT),
                (1, CANDIDATES)
            ]
        );

        // One turns the camera on, which takes another offer.
        room.sides[1].set_sending(&id, true, true, false);
        room.describe(1, &id, SdpKind::Offer, VIDEO);
        let news = room.news(0);
        assert_eq!(described(&news), [(SdpKind::Offer, VIDEO)]);
        assert!(news.contains(&CallEvent::Sending {
            call: id.clone(),
            sound: true,
            pictures: true,
            screen: false,
        }));
        room.describe(0, &id, SdpKind::Answer, VIDEO);
        assert_eq!(described(&room.news(1)), [(SdpKind::Answer, VIDEO)]);

        room.sides[0].hang_up(&id, false);
        room.settle();
        assert_eq!(
            room.news(1),
            [CallEvent::Ended {
                call: id.clone(),
                reason: CallEnd::HungUp
            }]
        );
        assert_eq!(room.news(0), []);
        assert!(room.sides.iter().all(|s| s.calls.is_empty()));
    }

    #[test]
    fn a_screen_goes_beside_the_camera_or_in_its_place() {
        let mut room = Room::two();
        let id = room.call(0, "a");
        room.sides[1].accept(&id);
        room.settle();
        room.describe(1, &id, SdpKind::Answer, OFFER);
        for side in 0..2 {
            let takes = CallEvent::TakesScreen(id.clone());
            assert!(room.news(side).contains(&takes), "{side}");
        }
        let told = |room: &mut Room| match &room.news(0)[..] {
            [
                ..,
                CallEvent::Sending {
                    sound,
                    pictures,
                    screen,
                    ..
                },
            ] => (*sound, *pictures, *screen),
            other => panic!("{other:?}"),
        };
        // The one stream there is has it.
        room.sides[1].set_sending(&id, true, false, true);
        room.settle();
        assert_eq!(told(&mut room), (true, true, false));
        let both = format!("{VIDEO}m=video 9 UDP/TLS/RTP/SAVPF 96\r\na=msid:{SCREEN_STREAM} s\r\n");
        room.describe(1, &id, SdpKind::Offer, &both);
        assert_eq!(told(&mut room), (true, false, true));
        room.sides[1].set_sending(&id, false, true, false);
        room.settle();
        assert_eq!(told(&mut room), (false, true, false));
    }

    /// Other clients call their streams as they like, and say what each is.
    #[test]
    fn the_screens_of_others_are_known_by_their_purpose() {
        let streams: Streams = serde_json::from_value(json!({
            "a1": { "purpose": "m.usermedia" },
            "b2": { "purpose": "m.screenshare" },
        }))
        .unwrap();
        let sdp = "m=video 9 x 96\r\na=msid:a1 b2\r\na=ssrc:5 msid:a1 b2\r\n\
                   m=video 9 x 96\r\na=msid:b2 t\r\na=ssrc:6 msid:b2 t\r\na=ssrc:6 cname:b2\r\n";
        assert_eq!(
            name_screens(sdp, Some(&streams)),
            "m=video 9 x 96\r\na=msid:a1 b2\r\na=ssrc:5 msid:a1 b2\r\n\
             m=video 9 x 96\r\na=msid:caelum-screen t\r\na=ssrc:6 msid:caelum-screen t\r\n\
             a=ssrc:6 cname:b2\r\n"
        );
        assert_eq!(name_screens(sdp, None), sdp);
    }

    #[test]
    fn a_call_rings_on_all_devices_until_one_answers() {
        let mut room = Room::new(&[
            ("@ann:x.org", "ANN"),
            ("@bob:x.org", "PHONE"),
            ("@bob:x.org", "LAPTOP"),
        ]);
        let id = room.call(0, "a");
        room.sides[2].accept(&id);
        room.settle();
        room.describe(2, &id, SdpKind::Answer, OFFER);
        assert_eq!(
            room.news(1).last(),
            Some(&CallEvent::Ended {
                call: id.clone(),
                reason: CallEnd::Elsewhere
            })
        );
        // The caller took that one.
        assert!(room.sides[2].ids() == std::slice::from_ref(&id));

        let id = room.call(0, "b");
        room.sides[1].decline(&id);
        room.settle();
        assert_eq!(
            room.news(2).last(),
            Some(&CallEvent::Ended {
                call: id.clone(),
                reason: CallEnd::Elsewhere
            })
        );
        assert_eq!(
            room.news(0).last(),
            Some(&CallEvent::Ended {
                call: id,
                reason: CallEnd::Declined
            })
        );
    }

    /// Such as the UI of the Android app, which looks up what came while
    /// the app ran in the background.
    #[test]
    fn a_declined_call_does_not_ring_after_a_restart() {
        let mut room = Room::two();
        let id = room.call(0, "a");
        room.sides[1].decline(&id);
        room.settle();
        let mut again = Calls::new(user_id!("@bob:x.org").to_owned(), "BOB".into());
        for event in room.events {
            again.told(event, room.now);
        }
        assert_eq!(again.ids(), []);
        assert!(matches!(again.take().last(),
            Some(Do::Tell(CallEvent::Ended { call, .. })) if *call == id));
    }

    #[test]
    fn nobody_answers() {
        let mut room = Room::two();
        let id = room.call(0, "a");
        room.wait(LIFETIME);
        let ended = |news: Vec<CallEvent>| match news.last() {
            Some(CallEvent::Ended { reason, .. }) => Some(reason.clone()),
            _ => None,
        };
        assert_eq!(ended(room.news(0)), Some(CallEnd::NoAnswer));
        assert_eq!(ended(room.news(1)), Some(CallEnd::Missed));

        // The caller gives up.
        let id2 = room.call(0, "b");
        room.sides[0].hang_up(&id2, false);
        room.settle();
        assert_eq!(ended(room.news(1)), Some(CallEnd::Missed));
        // What comes late rings no more.
        assert!(!room.sides[1].misses_invite(ANSWER, &json!({ "call_id": id.0 })));
        assert!(room.sides[1].misses_invite(ANSWER, &json!({ "call_id": "c" })));
    }

    #[test]
    fn an_old_or_foreign_invitation_does_not_ring() {
        let mut room = Room::two();
        let invite = |content: Value, age, rings| Told {
            room: room_id!("!r:x.org").to_owned(),
            sender: user_id!("@ann:x.org").to_owned(),
            name: "Ann".into(),
            kind: INVITE.into(),
            content,
            age,
            rings,
        };
        let content = |id: &str| {
            json!({
                "call_id": id, "version": "1", "party_id": "ANN", "lifetime": 60000,
                "offer": { "type": "offer", "sdp": VIDEO },
            })
        };
        let bob = &mut room.sides[1];
        bob.told(invite(content("old"), 60_000, true), 0);
        bob.told(invite(content("crowd"), 0, false), 0);
        let mut for_other = content("other");
        for_other["invitee"] = json!("@eve:x.org");
        bob.told(invite(for_other, 0, true), 0);
        assert_eq!(bob.take(), []);
        let mut for_bob = content("mine");
        for_bob["invitee"] = json!("@bob:x.org");
        for_bob["sdp_stream_metadata"] = json!({ "cam": { "purpose": "m.usermedia" } });
        bob.told(invite(for_bob, 0, false), 0);
        assert!(matches!(&bob.take()[..], [
            Do::Tell(CallEvent::Incoming(call)),
            Do::Tell(CallEvent::Sending { sound: true, pictures: true, .. }),
        ] if call.video));
    }

    #[test]
    fn those_who_call_each_other_at_once_get_one_call() {
        let mut room = Room::two();
        let r = room_id!("!r:x.org").to_owned();
        let ids = [CallId("b".into()), CallId("a".into())];
        for (side, id) in ids.iter().enumerate() {
            room.sides[side].start(id.clone(), r.clone(), None, false);
            room.sides[side].servers(id, Vec::new());
            let sdp = OFFER.to_owned();
            let kind = SdpKind::Offer;
            room.sides[side].describe(id, CallDescription { kind, sdp }, 0);
        }
        room.settle();
        assert!(
            room.news(0)
                .iter()
                .any(|n| matches!(n, CallEvent::Incoming(call)
            if call.call == ids[1] && call.replaces == Some(ids[0].clone())))
        );
        assert!(
            !room
                .news(1)
                .iter()
                .any(|n| matches!(n, CallEvent::Incoming(_)))
        );
        room.sides[0].accept(&ids[1]);
        room.settle();
        room.describe(0, &ids[1], SdpKind::Answer, OFFER);
        assert_eq!(described(&room.news(1)), [(SdpKind::Answer, OFFER)]);
    }

    /// Old clients and bridges speak version 0.
    #[test]
    fn version_0_works_too() {
        let mut room = Room::two();
        let told = |kind: &str, content: Value| Told {
            room: room_id!("!r:x.org").to_owned(),
            sender: user_id!("@ann:x.org").to_owned(),
            name: "Ann".into(),
            kind: kind.into(),
            content,
            age: 0,
            rings: true,
        };
        let bob = &mut room.sides[1];
        let id = CallId("old".into());
        bob.told(
            told(
                INVITE,
                json!({
                    "call_id": "old", "version": 0, "lifetime": 60000,
                    "offer": { "type": "offer", "sdp": OFFER },
                }),
            ),
            0,
        );
        bob.accept(&id);
        bob.servers(&id, Vec::new());
        let sdp = OFFER.to_owned();
        let kind = SdpKind::Answer;
        bob.describe(&id, CallDescription { kind, sdp }, 0);
        bob.set_sending(&id, false, false, false);
        bob.take();
        bob.told(
            told(
                CANDIDATES,
                json!({ "call_id": "old", "version": 0, "candidates": [
                    { "candidate": "candidate:1", "sdpMid": "audio", "sdpMLineIndex": 0 },
                ] }),
            ),
            0,
        );
        bob.hang_up(&id, false);
        let todo = bob.take();
        assert!(
            matches!(&todo[0], Do::Tell(CallEvent::Candidates { candidates: found, .. })
            if found[0].mid.as_deref() == Some("audio"))
        );
        assert!(matches!(&todo[1], Do::Send { kind: HANGUP, content, .. }
            if content["version"] == json!(0) && content.get("party_id").is_none()));
    }

    #[test]
    fn a_failed_invitation_ends_the_call() {
        let mut room = Room::two();
        let id = room.call(0, "a");
        room.news(0);
        room.sides[0].send_failed(&id, CANDIDATES, "no".into());
        assert_eq!(room.sides[0].take(), []);
        room.sides[0].send_failed(&id, INVITE, "no".into());
        room.settle();
        assert_eq!(
            room.news(0),
            [CallEvent::Ended {
                call: id,
                reason: CallEnd::Failed("no".into())
            }]
        );
    }
}
