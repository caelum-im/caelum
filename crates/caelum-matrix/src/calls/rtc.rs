// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Calls through media servers (MatrixRTC with LiveKit): what to do as people
//! come and go. Everyone in a call says so in the room's state (MSC3401 and
//! MSC4143) or with a sticky event (MSC4354), sends to their own homeserver's media server and receives from
//! those of the others (MSC4195), and tells the others' devices the key to
//! what they send. This does nothing itself, so it can be tested; [`super`]
//! and [`super::presence`] carry it out.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use caelum_core::{
    CallEnd, CallEvent, CallId, CallKey, CallMember, ConversationId, IncomingCall, MediaRoom,
};
use matrix_sdk::ruma::serde::Base64;
use matrix_sdk::ruma::serde::base64::Standard;
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId, OwnedServerName, OwnedUserId, UserId};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// The one call of a room, where servers and devices ask which one.
pub(super) const SLOT: &str = "m.call#ROOM";
pub(super) const NOTICE: &str = "org.matrix.msc4075.rtc.notification";
pub(super) const NOTICE_STABLE: &str = "m.rtc.notification";
pub(super) const DECLINE: &str = "org.matrix.msc4310.rtc.decline";
pub(super) const DECLINE_STABLE: &str = "m.rtc.decline";
pub(super) const KEYS: &str = "io.element.call.encryption_keys";
pub(super) const KEYS_STABLE: &str = "m.rtc.encryption_key";

/// How long the others ring, in milliseconds.
const LIFETIME: i64 = 90_000;
/// The longest anyone's call rings here.
const LONGEST: i64 = 120_000;
/// How long someone is in a call for whose device never says it is still
/// there, where they do not say.
const EXPIRES: i64 = 4 * 60 * 60 * 1000;
/// A key this old does not do for someone new, who could make out what was
/// said before they came.
const KEY_FRESH: i64 = 10_000;
/// How long the others have to receive a key before it is used.
const KEY_DELAY: i64 = 1_000;
/// When to try again what a server did not do.
const AGAIN: i64 = 10_000;
/// How often to ask for another member's media server.
const TRIES: u8 = 5;
/// How many keys to keep of devices that are not in the call yet.
const HELD: usize = 200;
/// How long the event that rings may take after the first one is in a call,
/// before it is looked for.
const LOOK_AFTER: i64 = 1_500;

/// A media server, as a homeserver offers it and members say they use it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Transport {
    /// Its own address, which homeservers give out tokens for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The homeserver that does; the member's if it does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<OwnedServerName>,
    /// The address of a service that gives out tokens, from before
    /// homeservers did.
    #[serde(
        default,
        rename = "livekit_service_url",
        skip_serializing_if = "Option::is_none"
    )]
    pub service: Option<String>,
}

impl Transport {
    /// The one to use of those offered. `user` is who offers them.
    pub fn choose(offered: &[Value], user: &UserId) -> Option<Self> {
        let usable = |kind: &str| {
            offered.iter().find_map(|one| {
                let found: Self = serde_json::from_value(one.clone()).ok()?;
                let of_use =
                    one["type"] == kind && (found.url.is_some() || found.service.is_some());
                of_use.then_some(found)
            })
        };
        let mut found = usable("m.livekit").or_else(|| usable("livekit"))?;
        if found.url.is_some() {
            found
                .server_name
                .get_or_insert_with(|| user.server_name().to_owned());
        }
        Some(found)
    }

    /// Two members with the same are in the same place.
    fn id(&self) -> String {
        match (&self.url, &self.server_name, &self.service) {
            (Some(url), Some(server), _) => format!("{url} {server}"),
            (Some(url), None, _) => url.clone(),
            (None, _, service) => service.clone().unwrap_or_default(),
        }
    }

    fn content(&self) -> Value {
        let mut content = json!(self);
        // Older clients know only this name, and only services.
        content["type"] = json!(match self.service {
            Some(_) => "livekit",
            None => "m.livekit",
        });
        content
    }
}

/// A device in the call of a room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Member {
    pub user: OwnedUserId,
    pub device: String,
    /// What the member calls this time in the call.
    pub id: String,
    pub name: String,
    pub avatar: Option<String>,
    /// Since when, and until when at most.
    pub since: i64,
    pub until: i64,
    /// It said so with a sticky event, which it sends anew from time to time
    /// for as long as it is there.
    pub sticky: bool,
    pub transport: Option<Transport>,
}

impl Member {
    /// Reads what a device says about being in a call, sent `at`. The name is
    /// still missing.
    pub fn read(content: &Value, sender: &UserId, at: i64) -> Option<Self> {
        if content["application"] != "m.call" || content["call_id"] != "" {
            return None;
        }
        if content["scope"].as_str().is_some_and(|s| s != "m.room") {
            return None;
        }
        let device = content["device_id"].as_str()?.to_owned();
        let since = content["created_ts"].as_i64().unwrap_or(at);
        let expires = content["expires"].as_i64().unwrap_or(EXPIRES);
        let id = match content["membershipID"].as_str() {
            Some(id) => id.to_owned(),
            None => format!("{sender}:{device}"),
        };
        let offered = content["foci_preferred"].as_array();
        Some(Self {
            user: sender.to_owned(),
            device,
            id,
            name: String::new(),
            avatar: None,
            since,
            until: since.saturating_add(expires),
            sticky: false,
            transport: offered.and_then(|offered| Transport::choose(offered, sender)),
        })
    }

    /// Reads what a device says with a sticky event (MSC4143 and MSC4354),
    /// which counts `until` then.
    pub fn read_sticky(content: &Value, sender: &UserId, at: i64, until: i64) -> Option<Self> {
        let slot = content["slot_id"].as_str()?;
        // The second is from before the slot had a name.
        if content["application"]["type"] != "m.call" || ![SLOT, "m.call#"].contains(&slot) {
            return None;
        }
        let member = &content["member"];
        // Who left says so without the rest.
        if member["membership"].as_str().is_some_and(|m| m != "join") {
            return None;
        }
        let of = |names: [&str; 2]| names.into_iter().find_map(|name| member[name].as_str());
        // Nobody speaks for others.
        if of(["user_id", "claimed_user_id"])? != sender.as_str() {
            return None;
        }
        let transports = [
            &content["transports"]["published"],
            &content["rtc_transports"],
        ];
        let offered = transports.into_iter().find_map(Value::as_array);
        Some(Self {
            user: sender.to_owned(),
            device: of(["device_id", "claimed_device_id"])?.to_owned(),
            id: member["id"].as_str()?.to_owned(),
            name: String::new(),
            avatar: None,
            since: at,
            until,
            sticky: true,
            transport: offered.and_then(|offered| Transport::choose(offered, sender)),
        })
    }

    /// What media servers call the device: which of them depends on who gave
    /// it its token.
    fn identities(&self) -> Vec<String> {
        let mut found = Vec::new();
        let Some(transport) = &self.transport else {
            return found;
        };
        if transport.url.is_some() {
            let name = json!([self.user, self.id]).to_string();
            let hash = Sha256::digest(name.as_bytes());
            found.push(Base64::<Standard, _>::new(hash.to_vec()).encode());
        }
        if transport.service.is_some() {
            found.push(format!("{}:{}", self.user, self.device));
        }
        found
    }

    fn known_as(&self) -> Known {
        (self.user.clone(), self.device.clone(), self.since)
    }
}

/// Someone a key was told to: the user, the device, and since when it is in
/// the call. Who left and came back has to be told again.
type Known = (OwnedUserId, String, i64);

/// The content of the state that says this device is in the call.
pub(super) fn membership(
    user: &UserId,
    device: &str,
    transport: &Transport,
    video: bool,
    created: Option<i64>,
    expires: i64,
) -> Value {
    let mut content = json!({
        "application": "m.call",
        "call_id": "",
        "scope": "m.room",
        "device_id": device,
        "membershipID": member_id(user, device),
        "expires": expires,
        "m.call.intent": intent(video),
        "focus_active": { "type": "livekit", "focus_selection": "multi_sfu" },
        "foci_preferred": [transport.content()],
    });
    if let Some(created) = created {
        content["created_ts"] = json!(created);
    }
    content
}

pub(super) const MEMBERSHIP_LASTS: i64 = EXPIRES;

pub(super) fn member_id(user: &UserId, device: &str) -> String {
    format!("{user}:{device}")
}

fn intent(video: bool) -> &'static str {
    if video { "video" } else { "audio" }
}

pub(super) fn is_notice(kind: &str) -> bool {
    [NOTICE, NOTICE_STABLE, DECLINE, DECLINE_STABLE].contains(&kind)
}

/// An event that rings, or that says someone does not want to be in the
/// call.
#[derive(Clone, Debug)]
pub(super) struct Notice {
    pub event: OwnedEventId,
    pub room: OwnedRoomId,
    pub sender: OwnedUserId,
    /// The sender's name.
    pub name: String,
    pub kind: String,
    pub content: Value,
    /// How long ago it was sent, in milliseconds.
    pub age: i64,
    /// The room is a chat between two.
    pub two: bool,
}

/// What a room and the homeserver have for a call.
#[derive(Clone, Debug)]
pub(super) struct Found {
    /// Everyone else in the room.
    pub others: usize,
    /// It is a chat between two.
    pub two: bool,
    /// It is marked as a chat with someone, where the user can choose a legacy
    /// call.
    pub direct: bool,
    /// The user may say in the room's state that they are in a call.
    pub may: bool,
    pub encrypted: bool,
    /// The homeserver's media server.
    pub transport: Option<Transport>,
}

/// A key, as it came from another device.
#[derive(Clone)]
pub(super) struct Told {
    pub user: OwnedUserId,
    pub device: String,
    pub id: String,
    pub index: u8,
    pub key: Vec<u8>,
}

impl Told {
    /// Reads the content of [`KEYS`] or [`KEYS_STABLE`]: the key, and the
    /// room it is for.
    pub fn read(content: &Value, user: &UserId) -> Option<(OwnedRoomId, Self)> {
        let room = OwnedRoomId::try_from(content["room_id"].as_str()?).ok()?;
        let media = [&content["media_key"], &content["keys"]];
        let media = media.into_iter().find(|media| media["key"].is_string())?;
        let device = content["member"]["claimed_device_id"].as_str()?;
        let id = [&content["member_id"], &content["member"]["id"]];
        let id = id.into_iter().find_map(Value::as_str);
        let told = Self {
            user: user.to_owned(),
            device: device.to_owned(),
            id: id.map_or_else(|| member_id(user, device), ToOwned::to_owned),
            index: u8::try_from(media["index"].as_u64()?).ok()?,
            key: Base64::<Standard>::parse(media["key"].as_str()?)
                .ok()?
                .into_inner(),
        };
        (!told.key.is_empty()).then_some((room, told))
    }
}

/// What is to be done.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Do {
    Tell(CallEvent),
    /// Find out what there is for a call, answered by [`Calls::found`].
    Find {
        call: CallId,
        room: OwnedRoomId,
    },
    /// The two have to connect to each other without a media server.
    Direct {
        call: CallId,
        room: OwnedRoomId,
        video: bool,
    },
    /// Ask for a token for a media server, answered by [`Calls::token`].
    Token {
        call: CallId,
        room: OwnedRoomId,
        transport: Transport,
        sends: bool,
    },
    /// Say that this device is in the call, until [`Do::Leave`]; answered by
    /// [`Calls::entered`].
    Enter {
        call: CallId,
        room: OwnedRoomId,
        transport: Transport,
        video: bool,
    },
    Leave(CallId),
    /// Send an event; the answer to [`NOTICE`] is [`Calls::rang`].
    Send {
        call: CallId,
        room: OwnedRoomId,
        kind: &'static str,
        content: Value,
    },
    /// Tell devices a key, answered by [`Calls::told_key`].
    TellKey {
        call: CallId,
        to: Vec<(OwnedUserId, String)>,
        content: Value,
    },
    /// Look for the event that rings, which may have come before others the
    /// sync did bring.
    Look(OwnedRoomId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// It rings here until then.
    Ringing {
        until: i64,
    },
    /// Waiting for what the homeserver has, and its token.
    Preparing,
    /// The room is being told.
    Entering,
    In,
}

/// What this device encrypts with.
struct OwnKey {
    index: u8,
    key: Vec<u8>,
    made: i64,
    told: Vec<Known>,
    /// Nobody knows it yet, so another one is in use.
    new: bool,
}

/// Where telling a key to the others is at.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Telling {
    No,
    /// It is on its way.
    Sending,
    /// It is used from then on.
    UseAt(i64),
    /// It did not go out, and is tried again then.
    Again(i64),
}

/// A media server of the call.
struct Server {
    transport: Transport,
    tries: u8,
    /// When to ask for a token again.
    again: Option<i64>,
}

struct Call {
    room: OwnedRoomId,
    stage: Stage,
    video: bool,
    /// The user chose to call without a media server.
    legacy: bool,
    /// The other side called.
    incoming: bool,
    /// The room is a chat between two, so the call is over once the other
    /// one is gone.
    two: bool,
    encrypted: bool,
    /// The event it rings by, the user's own or another's.
    notice: Option<OwnedEventId>,
    /// The others ring until then.
    calling: Option<i64>,
    /// Someone else was in it.
    met: bool,
    own: Option<Transport>,
    servers: BTreeMap<String, Server>,
    key: Option<OwnKey>,
    telling: Telling,
    /// Who is to know the key has changed since.
    dirty: bool,
    /// Keys of devices that are not in the call yet.
    held: Vec<Told>,
    members: Vec<CallMember>,
}

impl Call {
    fn new(room: OwnedRoomId, stage: Stage, video: bool) -> Self {
        Self {
            room,
            stage,
            video,
            legacy: false,
            incoming: matches!(stage, Stage::Ringing { .. }),
            two: false,
            encrypted: true,
            notice: None,
            calling: None,
            met: false,
            own: None,
            servers: BTreeMap::new(),
            key: None,
            telling: Telling::No,
            dirty: false,
            held: Vec::new(),
            members: Vec::new(),
        }
    }

    fn joined(&self) -> bool {
        matches!(self.stage, Stage::Entering | Stage::In)
    }
}

/// The calls of an account through media servers.
pub(super) struct Calls {
    own: OwnedUserId,
    device: String,
    calls: HashMap<CallId, Call>,
    /// Who is in the call of each room.
    rooms: HashMap<OwnedRoomId, Vec<Member>>,
    /// The names last told of each room's call.
    names: HashMap<OwnedRoomId, Vec<String>>,
    /// Events that ring for calls nobody is known to be in yet, and until
    /// when.
    early: Vec<(i64, Notice)>,
    /// Rooms whose event that rings is missing, and when to look for it.
    look: HashMap<OwnedRoomId, i64>,
    todo: Vec<Do>,
}

impl Calls {
    pub fn new(own: OwnedUserId, device: String) -> Self {
        Self {
            own,
            device,
            calls: HashMap::new(),
            rooms: HashMap::new(),
            names: HashMap::new(),
            early: Vec::new(),
            look: HashMap::new(),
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
    pub fn ringing(&self) -> impl Iterator<Item = &OwnedRoomId> {
        let rings = |call: &&Call| matches!(call.stage, Stage::Ringing { .. });
        self.calls.values().filter(rings).map(|call| &call.room)
    }

    /// The app is about to close. What rings goes on on other devices.
    pub fn leave(&mut self, id: &CallId) {
        let stage = self.calls.get(id).map(|call| call.stage);
        if !matches!(stage, Some(Stage::Ringing { .. })) {
            self.hang_up(id);
        }
    }

    /// The rooms of the calls there are.
    pub fn rooms(&self) -> impl Iterator<Item = &OwnedRoomId> {
        self.calls.values().map(|call| &call.room)
    }

    pub fn has(&self, id: &CallId) -> bool {
        self.calls.contains_key(id)
    }

    fn tell(&mut self, told: CallEvent) {
        self.todo.push(Do::Tell(told));
    }

    /// Forgets a call, and leaves it if the user is in it.
    fn forget(&mut self, id: &CallId) {
        if let Some(call) = self.calls.remove(id)
            && call.joined()
        {
            self.todo.push(Do::Leave(id.clone()));
        }
    }

    fn end(&mut self, id: &CallId, reason: CallEnd) {
        self.forget(id);
        self.tell(CallEvent::Ended {
            call: id.clone(),
            reason,
        });
    }

    fn fail(&mut self, id: &CallId, why: &str) {
        self.end(id, CallEnd::Failed(why.to_owned()));
    }

    /// The user calls, or joins the call that goes on.
    pub fn start(&mut self, id: CallId, room: OwnedRoomId, video: bool, legacy: bool) {
        // Joining what rings is taking it.
        let ringing = self.in_room(&room, |call| matches!(call.stage, Stage::Ringing { .. }));
        for ringing in ringing {
            self.end(&ringing, CallEnd::Elsewhere);
        }
        let mut call = Call::new(room.clone(), Stage::Preparing, video);
        call.legacy = legacy;
        self.calls.insert(id.clone(), call);
        self.todo.push(Do::Find { call: id, room });
    }

    pub fn accept(&mut self, id: &CallId) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        if matches!(call.stage, Stage::Ringing { .. }) {
            call.stage = Stage::Preparing;
            let room = call.room.clone();
            self.todo.push(Do::Find {
                call: id.clone(),
                room,
            });
        }
    }

    pub fn decline(&mut self, id: &CallId) {
        let Some(call) = self.calls.get(id) else {
            return;
        };
        if let (Stage::Ringing { .. }, Some(notice)) = (call.stage, &call.notice) {
            let content = json!({
                "m.relates_to": { "rel_type": "m.reference", "event_id": notice },
            });
            self.todo.push(Do::Send {
                call: id.clone(),
                room: call.room.clone(),
                kind: DECLINE,
                content,
            });
        }
        self.forget(id);
    }

    pub fn hang_up(&mut self, id: &CallId) {
        match self.calls.get(id).map(|call| call.stage) {
            Some(Stage::Ringing { .. }) => self.decline(id),
            Some(_) => self.forget(id),
            None => {}
        }
    }

    /// The answer to [`Do::Find`].
    pub fn found(&mut self, id: &CallId, found: Result<Found, String>) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        if call.stage != Stage::Preparing {
            return;
        }
        let found = match found {
            Ok(found) => found,
            Err(why) => return self.fail(id, &why),
        };
        if found.others == 0 {
            return self.fail(id, "Nobody else is in this chat.");
        }
        if call.legacy {
            if found.others > 1 {
                return self.fail(id, "Legacy calls are only between two.");
            }
            let (room, video) = (call.room.clone(), call.video);
            self.calls.remove(id);
            self.todo.push(Do::Direct {
                call: id.clone(),
                room,
                video,
            });
            return;
        }
        let (own, device) = (&self.own, &self.device);
        let there: Vec<&Member> = (self.rooms.get(&call.room).into_iter().flatten())
            .filter(|member| member.user != *own || member.device != *device)
            .collect();
        // Where the user's homeserver has none, another member's does.
        let transport =
            (found.transport).or_else(|| there.iter().find_map(|member| member.transport.clone()));
        // Whoever is called can be called otherwise.
        let hint = match !call.incoming && there.is_empty() && found.direct && found.others == 1 {
            true => " A legacy call may work.",
            false => "",
        };
        match transport {
            Some(transport) if found.may => {
                call.two = found.two;
                call.encrypted = found.encrypted;
                call.own = Some(transport.clone());
                self.ask(id, transport, true);
            }
            Some(_) => self.fail(id, &format!("This room does not let you join calls.{hint}")),
            None => self.fail(
                id,
                &format!("Your server has no media server for calls.{hint}"),
            ),
        }
    }

    fn ask(&mut self, id: &CallId, transport: Transport, sends: bool) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let server = Server {
            transport: transport.clone(),
            tries: 1,
            again: None,
        };
        call.servers.insert(transport.id(), server);
        self.todo.push(Do::Token {
            call: id.clone(),
            room: call.room.clone(),
            transport,
            sends,
        });
    }

    /// The answer to [`Do::Token`]: the media server's address and the token.
    pub fn token(
        &mut self,
        id: &CallId,
        transport: &Transport,
        got: Result<(String, String), String>,
        now: i64,
    ) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let place = transport.id();
        let sends = call.own.as_ref().is_some_and(|own| own.id() == place);
        let (url, token) = match got {
            Ok(got) => got,
            Err(why) if sends => {
                return self.fail(id, &format!("The media server for calls: {why}"));
            }
            Err(_) => {
                if let Some(server) = call.servers.get_mut(&place)
                    && server.tries < TRIES
                {
                    server.tries += 1;
                    server.again = Some(now + AGAIN);
                }
                return;
            }
        };
        let room = MediaRoom {
            id: place,
            url,
            token,
            sends,
            encrypted: call.encrypted,
        };
        let entering = sends && call.stage == Stage::Preparing;
        let (matrix_room, video) = (call.room.clone(), call.video);
        if entering {
            call.stage = Stage::Entering;
        }
        self.tell(CallEvent::Join {
            call: id.clone(),
            room,
        });
        if entering {
            self.todo.push(Do::Enter {
                call: id.clone(),
                room: matrix_room.clone(),
                transport: transport.clone(),
                video,
            });
            self.look_at(id, now);
        }
    }

    /// The answer to [`Do::Enter`]: the event that says this device is in the
    /// call.
    pub fn entered(&mut self, id: &CallId, event: Result<OwnedEventId, String>, now: i64) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let event = match event {
            Ok(event) => event,
            Err(why) => return self.fail(id, &why),
        };
        if call.stage != Stage::Entering {
            return;
        }
        call.stage = Stage::In;
        let (own, device) = (&self.own, &self.device);
        let alone = !(self.rooms.get(&call.room).into_iter().flatten())
            .any(|member| member.user != *own || member.device != *device);
        // Whoever is first lets the others know.
        if alone && !call.incoming {
            if call.two {
                call.calling = Some(now + LIFETIME);
            }
            let content = json!({
                "slot_id": SLOT,
                "m.mentions": { "user_ids": [], "room": true },
                "notification_type": if call.two { "ring" } else { "notification" },
                "m.relates_to": { "rel_type": "m.reference", "event_id": event },
                "sender_ts": now,
                "lifetime": LIFETIME,
                "m.call.intent": intent(call.video),
            });
            self.todo.push(Do::Send {
                call: id.clone(),
                room: call.room.clone(),
                kind: NOTICE,
                content,
            });
        }
        self.look_at(id, now);
        // Who called may have given up meanwhile.
        if self.calls.get(id).is_some_and(|c| c.incoming && c.two) && alone {
            self.end(id, CallEnd::HungUp);
        }
    }

    /// The event that rings went out.
    pub fn rang(&mut self, id: &CallId, event: Result<OwnedEventId, String>) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        match event {
            Ok(event) => {
                call.notice = Some(event);
                if call.two && !call.met {
                    self.tell(CallEvent::Ringing(id.clone()));
                }
            }
            Err(why) if call.two && !call.met => self.fail(id, &why),
            Err(_) => {}
        }
    }

    fn in_room(&self, room: &OwnedRoomId, which: impl Fn(&Call) -> bool) -> Vec<CallId> {
        (self.calls.iter())
            .filter(|(_, call)| call.room == *room && which(call))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Whether someone in a room's call is someone else than this device.
    fn others(&self, room: &OwnedRoomId) -> impl Iterator<Item = &Member> {
        (self.rooms.get(room).into_iter().flatten())
            .filter(|member| member.user != self.own || member.device != self.device)
    }

    /// Who is in the call of a room now.
    pub fn members(&mut self, room: &OwnedRoomId, mut members: Vec<Member>, now: i64) {
        members.retain(|member| member.until > now);
        // Saying it anew is no new coming.
        let before = self.rooms.get(room).map_or(&[][..], |before| before);
        for member in members.iter_mut().filter(|member| member.sticky) {
            let same = |b: &&Member| {
                b.sticky
                    && (&b.user, &b.device, &b.id) == (&member.user, &member.device, &member.id)
            };
            if let Some(before) = before.iter().find(same) {
                member.since = before.since;
            }
        }
        members.sort_by(|a, b| (a.since, &a.user, &a.device).cmp(&(b.since, &b.user, &b.device)));
        let before = match members.is_empty() {
            true => self.rooms.remove(room),
            false => self.rooms.insert(room.clone(), members),
        };
        let first = before.is_none_or(|before| before.is_empty());
        let mut names = BTreeSet::new();
        let names: Vec<String> = (self.rooms.get(room).into_iter().flatten())
            .filter(|member| names.insert(&member.user))
            .map(|member| member.name.clone())
            .collect();
        if self.names.get(room).map_or(&[][..], |names| names) != names {
            self.tell(CallEvent::Ongoing {
                conversation: ConversationId(room.to_string()),
                names: names.clone(),
            });
            match names.is_empty() {
                true => self.names.remove(room),
                false => self.names.insert(room.clone(), names),
            };
        }
        // What rings came before who is in the call.
        let theirs = self.others(room).any(|member| member.user != self.own);
        if theirs {
            let (came, still): (Vec<_>, Vec<_>) = std::mem::take(&mut self.early)
                .into_iter()
                .partition(|(_, notice)| notice.room == *room);
            self.early = still;
            let rung = !came.is_empty();
            for (until, notice) in came {
                if until > now {
                    self.ring(notice, until);
                }
            }
            let fresh = self.others(room).all(|m| now - m.since < LIFETIME);
            if first && !rung && fresh && self.in_room(room, |_| true).is_empty() {
                self.look.insert(room.clone(), now + LOOK_AFTER);
            }
        } else {
            self.look.remove(room);
        }
        for id in self.in_room(room, |_| true) {
            self.look_at(&id, now);
        }
    }

    /// The user is not in the room any more.
    pub fn left(&mut self, room: &OwnedRoomId) {
        for id in self.in_room(room, |_| true) {
            self.end(&id, CallEnd::HungUp);
        }
        self.members(room, Vec::new(), 0);
    }

    /// Draws the conclusions for a call from who is in it.
    fn look_at(&mut self, id: &CallId, now: i64) {
        let Some(call) = self.calls.get(id) else {
            return;
        };
        let room = call.room.clone();
        let others: Vec<Member> = self.others(&room).cloned().collect();
        let someone = others.iter().any(|member| member.user != self.own);
        if let Stage::Ringing { .. } = call.stage {
            if others.iter().any(|member| member.user == self.own) {
                self.end(id, CallEnd::Elsewhere);
            } else if !someone {
                self.end(id, CallEnd::Missed);
            }
            return;
        }
        if !call.joined() {
            return;
        }
        if call.two && call.met && !someone {
            return self.end(id, CallEnd::HungUp);
        }
        let own = Member {
            user: self.own.clone(),
            device: self.device.clone(),
            id: member_id(&self.own, &self.device),
            name: String::new(),
            avatar: None,
            since: now,
            until: i64::MAX,
            sticky: false,
            transport: call.own.clone(),
        };
        let own_name = (self.rooms.get(&room).into_iter().flatten())
            .find(|member| member.user == self.own)
            .map(|member| member.name.clone());
        let mut members = vec![CallMember {
            identities: own.identities(),
            address: self.own.to_string(),
            name: own_name.unwrap_or_else(|| self.own.localpart().to_owned()),
            avatar: None,
            own: true,
        }];
        members.extend(others.iter().map(|member| CallMember {
            identities: member.identities(),
            address: member.user.to_string(),
            name: member.name.clone(),
            avatar: member.avatar.clone(),
            own: false,
        }));
        let call = self.calls.get_mut(id).expect("looked up before");
        if someone {
            call.met = true;
            call.calling = None;
        }
        let changed = call.members != members;
        if changed {
            call.members = members.clone();
        }
        // Keys that came before who they are of.
        let (of_use, held): (Vec<Told>, Vec<Told>) = std::mem::take(&mut call.held)
            .into_iter()
            .partition(|told| others.iter().any(|member| is_of(told, member)));
        call.held = held;
        let missing: Vec<Transport> = {
            let mut seen = BTreeSet::new();
            (others.iter())
                .filter_map(|member| member.transport.clone())
                .filter(|transport| !call.servers.contains_key(&transport.id()))
                .filter(|transport| seen.insert(transport.id()))
                .collect()
        };
        if changed {
            self.tell(CallEvent::Members {
                call: id.clone(),
                members,
            });
        }
        for told in of_use {
            self.pass_on(id, &told);
        }
        for transport in missing {
            self.ask(id, transport, false);
        }
        self.share_key(id, now);
    }

    /// Another device told its key.
    pub fn key(&mut self, room: &OwnedRoomId, told: Told) {
        for id in self.in_room(room, |call| !matches!(call.stage, Stage::Ringing { .. })) {
            if self.others(room).any(|member| is_of(&told, member)) {
                self.pass_on(&id, &told);
            } else if let Some(call) = self.calls.get_mut(&id) {
                if call.held.len() == HELD {
                    call.held.remove(0);
                }
                call.held.push(told.clone());
            }
        }
    }

    fn pass_on(&mut self, id: &CallId, told: &Told) {
        let Some(call) = self.calls.get(id) else {
            return;
        };
        let identities: Vec<String> = self
            .others(&call.room)
            .find(|member| is_of(told, member))
            .map(Member::identities)
            .unwrap_or_default();
        for identity in identities {
            self.tell(CallEvent::Key {
                call: id.clone(),
                key: CallKey {
                    identity,
                    own: false,
                    index: told.index,
                    key: told.key.clone(),
                },
            });
        }
    }

    /// Makes sure that those in the call, and only they, know what this
    /// device encrypts with.
    fn share_key(&mut self, id: &CallId, now: i64) {
        let Some(call) = self.calls.get(id) else {
            return;
        };
        if !call.encrypted || !call.joined() {
            return;
        }
        let present: Vec<Known> = self.others(&call.room).map(Member::known_as).collect();
        let call = self.calls.get_mut(id).expect("looked up before");
        let first = call.key.is_none();
        call.key.get_or_insert_with(|| OwnKey::new(0, now));
        if first {
            self.use_key(id);
        }
        let call = self.calls.get_mut(id).expect("looked up before");
        match call.telling {
            // One thing after the other.
            Telling::Sending | Telling::UseAt(_) => {
                call.dirty = true;
                return;
            }
            Telling::Again(at) if at > now => return,
            Telling::Again(_) | Telling::No => call.telling = Telling::No,
        }
        call.dirty = false;
        let key = call.key.as_mut().expect("just made");
        let left = key.told.iter().any(|known| !present.contains(known));
        let came = present.iter().any(|known| !key.told.contains(known));
        if left || (came && !key.new && now - key.made >= KEY_FRESH) {
            *key = OwnKey::new(key.index.wrapping_add(1), now);
        }
        let to: Vec<Known> = (present.into_iter())
            .filter(|known| !key.told.contains(known))
            .collect();
        if to.is_empty() {
            // Nobody is left who would have to know before it is used.
            if key.new {
                call.telling = Telling::UseAt(now);
            }
            return;
        }
        let media = json!({
            "index": key.index,
            "key": Base64::<Standard, _>::new(key.key.clone()).encode(),
        });
        let member = member_id(&self.own, &self.device);
        let content = json!({
            "room_id": call.room,
            "member_id": member,
            "media_key": media,
            "keys": media,
            "member": { "claimed_device_id": self.device, "id": member },
        });
        key.told.extend(to.iter().cloned());
        call.telling = Telling::Sending;
        self.todo.push(Do::TellKey {
            call: id.clone(),
            to: to
                .into_iter()
                .map(|(user, device, _)| (user, device))
                .collect(),
            content,
        });
    }

    /// The answer to [`Do::TellKey`].
    pub fn told_key(&mut self, id: &CallId, ok: bool, now: i64) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let Some(key) = &mut call.key else {
            return;
        };
        call.telling = match (ok, key.new) {
            (true, true) => Telling::UseAt(now + KEY_DELAY),
            (true, false) => Telling::No,
            (false, _) => {
                key.told.clear();
                Telling::Again(now + AGAIN)
            }
        };
        if call.telling == Telling::No && call.dirty {
            self.share_key(id, now);
        }
    }

    /// Has this device encrypt with its latest key.
    fn use_key(&mut self, id: &CallId) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let Some(key) = &mut call.key else {
            return;
        };
        key.new = false;
        let (index, key) = (key.index, key.key.clone());
        self.tell(CallEvent::Key {
            call: id.clone(),
            key: CallKey {
                identity: member_id(&self.own, &self.device),
                own: true,
                index,
                key,
            },
        });
    }

    /// An event of [`is_notice`] came.
    pub fn told(&mut self, notice: Notice, now: i64) {
        if notice.kind == DECLINE || notice.kind == DECLINE_STABLE {
            return self.declined(&notice);
        }
        self.look.remove(&notice.room);
        if notice.sender == self.own || notice.content["notification_type"] != "ring" {
            return;
        }
        let mentions = &notice.content["m.mentions"];
        let meant = mentions["room"] == true
            || (mentions["user_ids"].as_array())
                .is_some_and(|users| users.iter().any(|user| *user == self.own.as_str()));
        let lifetime = notice.content["lifetime"].as_i64().unwrap_or(LIFETIME);
        let until = now + lifetime.min(LONGEST) - notice.age;
        if !meant || until <= now {
            return;
        }
        if self.others(&notice.room).any(|m| m.user != self.own) {
            self.ring(notice, until);
        } else {
            self.early.push((until, notice));
        }
    }

    fn ring(&mut self, notice: Notice, until: i64) {
        let room = &notice.room;
        let there = self.others(room).any(|member| member.user == self.own);
        if there || !self.in_room(room, |_| true).is_empty() {
            return;
        }
        let id = CallId(notice.event.to_string());
        let video = notice.content["m.call.intent"] == "video";
        let mut call = Call::new(room.clone(), Stage::Ringing { until }, video);
        call.two = notice.two;
        call.notice = Some(notice.event);
        self.calls.insert(id.clone(), call);
        self.tell(CallEvent::Incoming(IncomingCall {
            call: id,
            conversation: ConversationId(notice.room.to_string()),
            from: notice.name,
            video,
            group: !notice.two,
            replaces: None,
        }));
    }

    fn declined(&mut self, notice: &Notice) {
        let Some(of) = notice.content["m.relates_to"]["event_id"].as_str() else {
            return;
        };
        self.early
            .retain(|(_, ring)| ring.event != of || notice.sender != self.own);
        let is_it = |call: &Call| call.notice.as_ref().is_none_or(|event| event == of);
        for id in self.in_room(&notice.room, is_it) {
            let call = &self.calls[&id];
            let ringing = matches!(call.stage, Stage::Ringing { .. });
            if notice.sender == self.own {
                if ringing {
                    self.end(&id, CallEnd::Elsewhere);
                }
            } else if call.two && !call.incoming && !call.met && call.joined() {
                self.end(&id, CallEnd::Declined);
            }
        }
    }

    /// When [`Self::on_time`] is due next.
    pub fn deadline(&self) -> Option<i64> {
        let calls = self.calls.values().flat_map(|call| {
            let ringing = match call.stage {
                Stage::Ringing { until } => Some(until),
                _ => None,
            };
            let key = match call.telling {
                Telling::UseAt(at) | Telling::Again(at) => Some(at),
                _ => None,
            };
            let servers = call.servers.values().filter_map(|server| server.again);
            servers.chain([ringing, key, call.calling].into_iter().flatten())
        });
        let gone = self.rooms.values().flatten().map(|member| member.until);
        let early = self.early.iter().map(|(until, _)| *until);
        let look = self.look.values().copied();
        calls.chain(gone).chain(early).chain(look).min()
    }

    pub fn on_time(&mut self, now: i64) {
        self.early.retain(|(until, _)| *until > now);
        let expired: Vec<OwnedRoomId> = (self.rooms.iter())
            .filter(|(_, members)| members.iter().any(|member| member.until <= now))
            .map(|(room, _)| room.clone())
            .collect();
        for room in expired {
            let members = self.rooms[&room].clone();
            self.members(&room, members, now);
        }
        let due: Vec<OwnedRoomId> = (self.look.iter())
            .filter(|(_, at)| **at <= now)
            .map(|(room, _)| room.clone())
            .collect();
        for room in due {
            self.look.remove(&room);
            self.todo.push(Do::Look(room));
        }
        for id in self.ids() {
            let Some(call) = self.calls.get_mut(&id) else {
                continue;
            };
            if matches!(call.stage, Stage::Ringing { until } if until <= now) {
                self.end(&id, CallEnd::Missed);
                continue;
            }
            if call.calling.is_some_and(|until| until <= now) {
                self.end(&id, CallEnd::NoAnswer);
                continue;
            }
            let room = call.room.clone();
            let mut again = Vec::new();
            for server in call.servers.values_mut() {
                if server.again.is_some_and(|at| at <= now) {
                    server.again = None;
                    again.push(server.transport.clone());
                }
            }
            self.todo
                .extend(again.into_iter().map(|transport| Do::Token {
                    call: id.clone(),
                    room: room.clone(),
                    transport,
                    sends: false,
                }));
            match self.calls[&id].telling {
                Telling::UseAt(at) if at <= now => {
                    self.use_key(&id);
                    self.calls.get_mut(&id).expect("just seen").telling = Telling::No;
                    self.share_key(&id, now);
                }
                Telling::Again(at) if at <= now => self.share_key(&id, now),
                _ => {}
            }
        }
    }
}

impl OwnKey {
    fn new(index: u8, made: i64) -> Self {
        let mut key = vec![0u8; 32];
        // Without randomness no connection could be encrypted either.
        getrandom::fill(&mut key).expect("the system has no randomness");
        Self {
            index,
            key,
            made,
            told: Vec::new(),
            new: true,
        }
    }
}

/// Whether a key is of this member.
fn is_of(told: &Told, member: &Member) -> bool {
    told.user == member.user && told.device == member.device && told.id == member.id
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: &str = "!room:example.org";
    const ANN: &str = "@ann:example.org";
    const BOB: &str = "@bob:other.org";
    const CAT: &str = "@cat:example.org";

    fn room() -> OwnedRoomId {
        ROOM.try_into().unwrap()
    }

    fn user(id: &str) -> OwnedUserId {
        id.try_into().unwrap()
    }

    fn event(id: &str) -> OwnedEventId {
        format!("${id}").try_into().unwrap()
    }

    /// The media server of a user's homeserver.
    fn transport(id: &str) -> Transport {
        let server = user(id).server_name().to_owned();
        Transport {
            url: Some(format!("wss://sfu.{server}")),
            server_name: Some(server),
            service: None,
        }
    }

    /// A user who is in the call with a phone since then.
    fn member(id: &str, since: i64) -> Member {
        let own = transport(id);
        let content = membership(&user(id), "PHONE", &own, true, Some(since), EXPIRES);
        let mut member = Member::read(&content, &user(id), 5).unwrap();
        member.name = user(id).localpart().to_owned();
        member
    }

    fn found(others: usize) -> Found {
        Found {
            others,
            two: others == 1,
            direct: others == 1,
            may: true,
            encrypted: true,
            transport: Some(transport(ANN)),
        }
    }

    fn call() -> CallId {
        CallId("call".into())
    }

    /// Ann, whose phone it is.
    fn calls() -> Calls {
        Calls::new(user(ANN), "PHONE".into())
    }

    /// Brings Ann into a call at `now`, and returns what there was to do.
    fn enter(calls: &mut Calls, id: &CallId, others: usize, now: i64) -> Vec<Do> {
        calls.found(id, Ok(found(others)));
        let mut done = calls.take();
        let got = Ok(("wss://sfu.example.org".into(), "token".into()));
        calls.token(id, &transport(ANN), got, now);
        calls.entered(id, Ok(event("ann")), now);
        done.extend(calls.take());
        done
    }

    /// The people keys went to, and the index of the last one.
    fn keys_to(done: &[Do]) -> (Vec<String>, Option<u64>) {
        let mut index = None;
        let mut names = Vec::new();
        for one in done {
            if let Do::TellKey { to, content, .. } = one {
                index = content["media_key"]["index"].as_u64();
                names.extend(to.iter().map(|(user, _)| user.localpart().to_owned()));
            }
        }
        (names, index)
    }

    /// The index of the key this device encrypts with from now on.
    fn uses(done: &[Do]) -> Option<u8> {
        done.iter().rev().find_map(|one| match one {
            Do::Tell(CallEvent::Key { key, .. }) if key.own => Some(key.index),
            _ => None,
        })
    }

    fn ended(done: &[Do]) -> Option<&CallEnd> {
        done.iter().find_map(|one| match one {
            Do::Tell(CallEvent::Ended { reason, .. }) => Some(reason),
            _ => None,
        })
    }

    fn sent(done: &[Do], kind: &str) -> Option<Value> {
        done.iter().find_map(|one| match one {
            Do::Send {
                kind: sent,
                content,
                ..
            } if *sent == kind => Some(content.clone()),
            _ => None,
        })
    }

    fn rings(from: &str, age: i64) -> Notice {
        Notice {
            event: event("ring"),
            room: room(),
            sender: user(from),
            name: user(from).localpart().to_owned(),
            kind: NOTICE.into(),
            content: json!({
                "notification_type": "ring",
                "m.mentions": { "user_ids": [], "room": true },
                "lifetime": 30_000,
                "m.call.intent": "video",
            }),
            age,
            two: true,
        }
    }

    #[test]
    fn a_call_between_two_rings_and_ends_with_the_other() {
        let mut calls = calls();
        calls.start(call(), room(), true, false);
        let find = Do::Find {
            call: call(),
            room: room(),
        };
        assert_eq!(calls.take(), [find]);
        let done = enter(&mut calls, &call(), 1, 1_000);
        // The media server gives a token before the room is told anything.
        let place = |wanted: fn(&Do) -> bool| done.iter().position(wanted).unwrap();
        let token = place(|one| matches!(one, Do::Token { sends: true, .. }));
        let join = place(|one| matches!(one, Do::Tell(CallEvent::Join { .. })));
        assert!(token < join && join < place(|one| matches!(one, Do::Enter { .. })));
        let notice = sent(&done, NOTICE).unwrap();
        assert_eq!(notice["notification_type"], "ring");
        assert_eq!(notice["m.relates_to"]["event_id"], "$ann");
        assert_eq!(notice["m.call.intent"], "video");
        assert_eq!(uses(&done), Some(0));

        calls.rang(&call(), Ok(event("ring")));
        assert_eq!(calls.take(), [Do::Tell(CallEvent::Ringing(call()))]);
        calls.members(&room(), vec![member(ANN, 1_000), member(BOB, 5_000)], 5_000);
        let done = calls.take();
        let asked = Do::Token {
            call: call(),
            room: room(),
            transport: transport(BOB),
            sends: false,
        };
        assert!(done.contains(&asked));
        assert_eq!(keys_to(&done), (vec!["bob".into()], Some(0)));
        // Nobody rings any more.
        calls.on_time(1_000 + LIFETIME);
        assert_eq!(ended(&calls.take()), None);
        calls.members(&room(), vec![member(ANN, 1_000)], 100_000);
        let done = calls.take();
        assert_eq!(ended(&done), Some(&CallEnd::HungUp));
        assert!(done.contains(&Do::Leave(call())));
    }

    #[test]
    fn nobody_answers_or_declines() {
        for declines in [false, true] {
            let mut calls = calls();
            calls.start(call(), room(), false, false);
            enter(&mut calls, &call(), 1, 0);
            calls.rang(&call(), Ok(event("ring")));
            if declines {
                let mut no = rings(BOB, 0);
                no.kind = DECLINE.into();
                no.content = json!({ "m.relates_to": { "event_id": "$other" } });
                calls.told(no.clone(), 5_000);
                assert_eq!(ended(&calls.take()), None);
                no.content = json!({ "m.relates_to": { "event_id": "$ring" } });
                calls.told(no, 5_000);
                assert_eq!(ended(&calls.take()), Some(&CallEnd::Declined));
            } else {
                assert_eq!(calls.deadline(), Some(LIFETIME));
                calls.on_time(LIFETIME);
                assert_eq!(ended(&calls.take()), Some(&CallEnd::NoAnswer));
            }
            assert_eq!(calls.ids(), []);
        }
    }

    #[test]
    fn a_group_is_told_and_stays() {
        let mut calls = calls();
        calls.start(call(), room(), false, false);
        let done = enter(&mut calls, &call(), 3, 0);
        let notice = sent(&done, NOTICE).unwrap();
        assert_eq!(notice["notification_type"], "notification");
        assert_eq!(notice["m.call.intent"], "audio");
        calls.on_time(LIFETIME);
        calls.members(&room(), vec![member(ANN, 0), member(BOB, 1)], 100_000);
        calls.members(&room(), vec![member(ANN, 0)], 200_000);
        assert_eq!(ended(&calls.take()), None);
        // Who joins a call that goes on tells nobody.
        calls.hang_up(&call());
        calls.members(&room(), vec![member(BOB, 300_000)], 300_000);
        calls.take();
        calls.start(call(), room(), false, false);
        let done = enter(&mut calls, &call(), 3, 300_000);
        assert_eq!(sent(&done, NOTICE), None);
    }

    #[test]
    fn it_rings_while_someone_is_there() {
        let mut calls = calls();
        // The event may come before who is in the call.
        calls.told(rings(BOB, 10_000), 0);
        assert_eq!(calls.take(), []);
        calls.members(&room(), vec![member(BOB, 0)], 0);
        let incoming = CallEvent::Incoming(IncomingCall {
            call: CallId("$ring".into()),
            conversation: ConversationId(ROOM.into()),
            from: "bob".into(),
            video: true,
            group: false,
            replaces: None,
        });
        assert!(calls.take().contains(&Do::Tell(incoming.clone())));
        assert_eq!(calls.deadline(), Some(20_000));
        calls.members(&room(), vec![], 5_000);
        assert_eq!(ended(&calls.take()), Some(&CallEnd::Missed));

        // Or after.
        calls.members(&room(), vec![member(BOB, 0)], 0);
        assert_eq!(calls.deadline(), Some(LOOK_AFTER));
        calls.told(rings(BOB, 0), 0);
        assert!(calls.take().contains(&Do::Tell(incoming)));
        // Another of Ann's devices takes it.
        let mut laptop = member(ANN, 0);
        laptop.device = "LAPTOP".into();
        calls.members(&room(), vec![member(BOB, 0), laptop], 5_000);
        assert_eq!(ended(&calls.take()), Some(&CallEnd::Elsewhere));
    }

    #[test]
    fn what_does_not_mean_the_user_does_not_ring() {
        let mut calls = calls();
        calls.members(&room(), vec![member(BOB, 0)], 0);
        calls.take();
        let mut others = rings(BOB, 0);
        others.content["m.mentions"] = json!({ "user_ids": [CAT] });
        calls.told(others, 0);
        let mut quiet = rings(BOB, 0);
        quiet.content["notification_type"] = json!("notification");
        calls.told(quiet, 0);
        calls.told(rings(BOB, 40_000), 0);
        calls.told(rings(ANN, 0), 0);
        assert_eq!(calls.take(), []);
        let mut meant = rings(BOB, 0);
        meant.content["m.mentions"] = json!({ "user_ids": [ANN] });
        calls.told(meant, 0);
        assert_eq!(calls.ids().len(), 1);
    }

    #[test]
    fn a_call_is_taken_or_declined() {
        let mut calls = calls();
        let ring = CallId("$ring".into());
        calls.members(&room(), vec![member(BOB, 0)], 0);
        calls.told(rings(BOB, 0), 0);
        calls.take();
        calls.decline(&ring);
        let no = sent(&calls.take(), DECLINE).unwrap();
        assert_eq!(no["m.relates_to"]["event_id"], "$ring");
        assert_eq!(calls.ids(), []);

        calls.told(rings(BOB, 0), 0);
        calls.take();
        calls.accept(&ring);
        let done = enter(&mut calls, &ring, 1, 0);
        assert!(done.iter().any(|one| matches!(one, Do::Enter { .. })));
        assert_eq!(sent(&done, NOTICE), None);
        assert_eq!(ended(&done), None);
        // They gave up while this device was on its way.
        calls.members(&room(), vec![member(ANN, 0)], 0);
        assert_eq!(ended(&calls.take()), Some(&CallEnd::HungUp));
    }

    #[test]
    fn keys_follow_who_is_there() {
        let mut calls = calls();
        calls.start(call(), room(), false, false);
        enter(&mut calls, &call(), 3, 0);
        let there = |people: &[(&str, i64)]| -> Vec<Member> {
            let mut members = vec![member(ANN, 0)];
            members.extend(people.iter().map(|(id, since)| member(id, *since)));
            members
        };
        calls.members(&room(), there(&[(BOB, 1_000)]), 1_000);
        assert_eq!(keys_to(&calls.take()), (vec!["bob".into()], Some(0)));
        // Someone right after gets the same key, once the first has it.
        calls.members(&room(), there(&[(BOB, 1_000), (CAT, 2_000)]), 2_000);
        assert_eq!(keys_to(&calls.take()), (vec![], None));
        calls.told_key(&call(), true, 2_500);
        assert_eq!(keys_to(&calls.take()), (vec!["cat".into()], Some(0)));
        calls.told_key(&call(), true, 2_600);
        // Who leaves cannot make out what is said from then on. The others
        // get to know the new key before it is used.
        calls.members(&room(), there(&[(BOB, 1_000)]), 5_000);
        let done = calls.take();
        assert_eq!(keys_to(&done), (vec!["bob".into()], Some(1)));
        assert_eq!(uses(&done), None);
        calls.told_key(&call(), true, 5_100);
        assert_eq!(calls.deadline(), Some(5_100 + KEY_DELAY));
        calls.on_time(5_100 + KEY_DELAY);
        assert_eq!(uses(&calls.take()), Some(1));
        // Who comes later cannot make out what was said before.
        calls.members(&room(), there(&[(BOB, 1_000), (CAT, 60_000)]), 60_000);
        let done = calls.take();
        assert_eq!(keys_to(&done), (vec!["bob".into(), "cat".into()], Some(2)));
        // What does not go out is tried again.
        calls.told_key(&call(), false, 60_100);
        assert_eq!(keys_to(&calls.take()), (vec![], None));
        calls.on_time(60_100 + AGAIN);
        let (names, _) = keys_to(&calls.take());
        assert_eq!(names, ["bob", "cat"]);
    }

    #[test]
    fn keys_wait_for_who_they_are_of() {
        let mut calls = calls();
        calls.start(call(), room(), false, false);
        enter(&mut calls, &call(), 3, 0);
        let content = json!({
            "room_id": ROOM,
            "member_id": member_id(&user(BOB), "PHONE"),
            "media_key": { "index": 7, "key": "AQID" },
            "member": { "claimed_device_id": "PHONE" },
        });
        let (id, told) = Told::read(&content, &user(BOB)).unwrap();
        calls.key(&id, told);
        assert_eq!(calls.take(), []);
        calls.members(&room(), vec![member(ANN, 0), member(BOB, 1)], 1);
        let done = calls.take();
        let key = done.iter().find_map(|one| match one {
            Do::Tell(CallEvent::Key { key, .. }) if !key.own => Some(key),
            _ => None,
        });
        let key = key.unwrap();
        assert_eq!((key.index, &key.key[..]), (7, &[1, 2, 3][..]));
        // Who it is of goes by the same name among the members.
        let named = done.iter().any(|one| match one {
            Do::Tell(CallEvent::Members { members, .. }) => {
                members.iter().any(|m| m.identities.contains(&key.identity))
            }
            _ => false,
        });
        assert!(named);
    }

    #[test]
    fn the_user_chooses_the_kind_of_call() {
        // A legacy one goes without the media server there is.
        let mut calls = calls();
        calls.start(call(), room(), true, true);
        calls.take();
        calls.found(&call(), Ok(found(1)));
        let direct = Do::Direct {
            call: call(),
            room: room(),
            video: true,
        };
        assert_eq!(calls.take(), [direct]);
        assert!(!calls.has(&call()));
        calls.start(call(), room(), true, true);
        calls.take();
        calls.found(&call(), Ok(found(2)));
        assert!(matches!(ended(&calls.take()), Some(CallEnd::Failed(_))));
        // Any other does not become one, but says that it may work.
        for (others, may, offered) in [
            (1, true, None),
            (1, false, Some(transport(ANN))),
            (2, true, None),
        ] {
            calls.start(call(), room(), true, false);
            calls.take();
            let mut found = found(others);
            (found.may, found.transport) = (may, offered);
            calls.found(&call(), Ok(found));
            let done = calls.take();
            let Some(CallEnd::Failed(why)) = ended(&done) else {
                panic!("it goes on: {done:?}");
            };
            assert_eq!(why.contains("legacy call"), others == 1);
        }
    }

    #[test]
    fn another_members_media_server_does() {
        let mut calls = calls();
        calls.members(&room(), vec![member(BOB, 0)], 0);
        calls.start(call(), room(), true, false);
        calls.take();
        let mut found = found(1);
        found.transport = None;
        calls.found(&call(), Ok(found));
        let asked = Do::Token {
            call: call(),
            room: room(),
            transport: transport(BOB),
            sends: true,
        };
        assert_eq!(calls.take(), [asked]);
    }

    #[test]
    fn the_room_knows_who_is_in_its_call() {
        let mut calls = calls();
        let ongoing = |names: &[&str]| {
            Do::Tell(CallEvent::Ongoing {
                conversation: ConversationId(ROOM.into()),
                names: names.iter().map(|name| name.to_string()).collect(),
            })
        };
        let mut laptop = member(BOB, 2);
        laptop.device = "LAPTOP".into();
        let members = vec![member(BOB, 0), member(CAT, 1), laptop];
        calls.members(&room(), members.clone(), 5);
        assert_eq!(calls.take(), [ongoing(&["bob", "cat"])]);
        calls.members(&room(), members, 5);
        assert_eq!(calls.take(), []);
        // What rings for it may have been missed.
        calls.on_time(5 + LOOK_AFTER);
        assert_eq!(calls.take(), [Do::Look(room())]);
        // Nobody is in a call for ever without saying so again.
        calls.on_time(EXPIRES);
        assert_eq!(calls.take(), [ongoing(&["cat", "bob"])]);
        calls.on_time(EXPIRES + 2);
        assert_eq!(calls.take(), [ongoing(&[])]);
    }

    #[test]
    fn memberships_read_as_others_write_them() {
        let content = json!({
            "application": "m.call",
            "call_id": "",
            "scope": "m.room",
            "device_id": "PHONE",
            "expires": 14_400_000,
            "focus_active": { "type": "livekit", "focus_selection": "multi_sfu" },
            "foci_preferred": [
                { "type": "other" },
                { "type": "livekit", "livekit_service_url": "https://jwt.other.org" },
            ],
        });
        let member = Member::read(&content, &user(BOB), 100).unwrap();
        assert_eq!((member.since, member.until), (100, 100 + EXPIRES));
        assert_eq!(member.id, "@bob:other.org:PHONE");
        assert_eq!(member.identities(), ["@bob:other.org:PHONE"]);
        // Homeservers call the device otherwise than services.
        let member = super::tests::member(BOB, 0);
        // printf '["@bob:other.org","@bob:other.org:PHONE"]' | sha256sum
        assert_eq!(member.identities(), [BOB_HASH]);
        assert_eq!(Member::read(&json!({}), &user(BOB), 0), None);
    }

    #[test]
    fn who_says_so_with_a_sticky_event_is_there_too() {
        // As Element Call writes it, with a member id of its own each time.
        let content = json!({
            "application": { "type": "m.call", "intent": "video" },
            "slot_id": SLOT,
            "transports": {
                "published": [{ "type": "m.livekit", "url": "wss://sfu.other.org" }],
                "can_subscribe": ["m.livekit"],
            },
            "member": {
                "user_id": BOB, "device_id": "PHONE", "id": "4f1c", "membership": "join",
            },
            "msc4354_sticky_key": "4f1c",
        });
        let read = |content: &Value, at| Member::read_sticky(content, &user(BOB), at, at + 3600);
        let bob = read(&content, 100).unwrap();
        assert_eq!((&*bob.device, &*bob.id, bob.until), ("PHONE", "4f1c", 3700));
        let transport = bob.transport.clone().unwrap();
        assert_eq!(transport.server_name.unwrap(), "other.org");

        // As it was written before.
        let older = json!({
            "application": { "type": "m.call" },
            "slot_id": SLOT,
            "rtc_transports": [{
                "type": "livekit", "livekit_service_url": "https://jwt.other.org",
            }],
            "member": { "claimed_user_id": BOB, "claimed_device_id": "PHONE", "id": "4f1c" },
            "msc4354_sticky_key": "4f1c",
        });
        let member = read(&older, 100).unwrap();
        assert_eq!(member.identities(), ["@bob:other.org:PHONE"]);

        let mut gone = content.clone();
        gone["member"] = json!({ "id": "4f1c", "membership": "leave" });
        assert_eq!(read(&gone, 100), None);
        let mut other = content.clone();
        other["member"]["user_id"] = json!(CAT);
        assert_eq!(read(&other, 100), None, "nobody speaks for others");
        let mut elsewhere = content.clone();
        elsewhere["slot_id"] = json!("m.call#breakout");
        assert_eq!(read(&elsewhere, 100), None);

        // Saying so again does not make them new.
        let mut calls = calls();
        calls.members(&room(), vec![bob], 200);
        calls.members(&room(), vec![read(&content, 3000).unwrap()], 3000);
        let [member] = &calls.rooms[&room()][..] else {
            panic!("one member");
        };
        assert_eq!((member.since, member.until), (100, 6600));
    }

    const BOB_HASH: &str = "TtFacTljU0PeXeiCO5l0yb+Fr96GzowEBIDSd7DWXeI";
}
