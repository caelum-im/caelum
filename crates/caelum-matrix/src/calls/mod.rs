// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Voice and video calls: one task per account tells the rooms and the UI
//! what the two sides of a call agree on, in order.

mod legacy;
mod presence;
mod record;
mod rtc;

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use anyhow::{Context as _, Result};
use caelum_core::rt::{self, JoinHandle};
use caelum_core::{
    CallCommand, CallEnd, CallEvent, CallId, EventSink, IceServer, RingingCalls, now_ms,
};
use matrix_sdk::deserialized_responses::{EncryptionInfo, TimelineEvent};
use matrix_sdk::event_handler::{EventHandlerHandle, RawEvent};
use matrix_sdk::room::MessagesOptions;
use matrix_sdk::ruma::api::client::voip::get_turn_server_info;
use matrix_sdk::ruma::events::{AnySyncStateEvent, AnySyncTimelineEvent, AnyToDeviceEvent};
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedEventId, OwnedRoomId, OwnedUserId, RoomId, UInt};
use matrix_sdk::{Client, Room, RoomMemberships, RoomState};
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};

use crate::error::SdkResult as _;
use crate::push;
use legacy::Told;
use presence::Presence;
pub(crate) use record::{Records, events, rang, started};
use rtc::{Found, Notice, Transport};

/// Events about calls older than this are history.
const FRESH: i64 = 90_000;
/// How many events of a room to look through for an invitation the sync
/// skipped.
const LOOKED_AT: u32 = 40;
/// How long signing out and closing the app wait for the calls to end.
const FAREWELL: Duration = Duration::from_secs(3);
/// How many events to remember having seen.
const SEEN: usize = 500;

enum Ask {
    Command(CallCommand),
    /// The sync brought an event.
    Came(OwnedRoomId, Raw<AnySyncTimelineEvent>),
    /// The latest events of a room, oldest first, looked up as the sync had
    /// skipped some.
    Looked(OwnedRoomId, Vec<Raw<AnySyncTimelineEvent>>),
    Servers(CallId, Vec<IceServer>),
    /// An event of a call went out, or did not.
    Sent(CallId, &'static str, Result<OwnedEventId, String>),
    /// Someone came to the call of a room, or left it.
    Members(OwnedRoomId),
    /// What there is for a call in a room.
    Found(CallId, Result<Found, String>),
    /// A media server's address, and a token for it.
    Token(CallId, Transport, Result<(String, String), String>),
    /// This device is in a call by this event.
    Entered(CallId, Result<OwnedEventId, String>),
    /// Another device's key for the call of a room.
    Key(OwnedRoomId, rtc::Told),
    /// Whether the others were told this device's key.
    ToldKey(CallId, bool),
    Finish(oneshot::Sender<()>),
}

/// The calls of an account.
pub(crate) struct Calls {
    asks: mpsc::UnboundedSender<Ask>,
    /// The rooms with a call, whose every event is to sync.
    pub(crate) rooms: watch::Receiver<HashSet<OwnedRoomId>>,
    client: Client,
    handlers: Vec<EventHandlerHandle>,
    /// Listens to the sticky events.
    sticky: JoinHandle<()>,
    task: JoinHandle<()>,
}

/// What each event says about itself.
#[derive(Deserialize)]
struct Envelope {
    event_id: OwnedEventId,
    sender: OwnedUserId,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    content: Value,
    state_key: Option<String>,
    origin_server_ts: i64,
    #[serde(default)]
    unsigned: Unsigned,
}

#[derive(Default, Deserialize)]
struct Unsigned {
    age: Option<i64>,
}

impl Envelope {
    fn age(&self) -> i64 {
        // The server's word is better than comparing two clocks.
        self.unsigned
            .age
            .unwrap_or_else(|| now_ms() - self.origin_server_ts)
    }

    fn is_call(&self) -> bool {
        is_call(&self.kind)
    }

    fn leaves(&self) -> bool {
        self.kind == "m.room.member"
            && matches!(self.content["membership"].as_str(), Some("leave" | "ban"))
    }
}

fn is_call(kind: &str) -> bool {
    kind.starts_with("m.call.") || kind.starts_with("org.matrix.call.") || rtc::is_notice(kind)
}

impl Calls {
    pub(crate) fn start(
        client: Client,
        events: EventSink,
        ringing: RingingCalls,
        rang: Vec<OwnedRoomId>,
    ) -> Result<Self> {
        let own = client.user_id().context("no user id")?.to_owned();
        let device = client.device_id().context("no device id")?.to_string();
        let (asks, asked) = mpsc::unbounded_channel();
        let came = asks.clone();
        let timeline = client.add_event_handler(
            move |event: AnySyncTimelineEvent, raw: RawEvent, room: Room| {
                use matrix_sdk::ruma::events::AnySyncMessageLikeEvent::RoomEncrypted;
                let locked = matches!(event, AnySyncTimelineEvent::MessageLike(RoomEncrypted(_)));
                let of_use = locked
                    || match event.event_type().to_string().as_str() {
                        "m.room.member" => true,
                        kind => is_call(kind),
                    };
                if of_use && let Ok(raw) = Raw::from_json_string(raw.get().to_owned()) {
                    let room_id = room.room_id().to_owned();
                    if locked {
                        unlock(room, raw, came.clone());
                    } else {
                        let _ = came.send(Ask::Came(room_id, raw));
                    }
                }
                async {}
            },
        );
        let came = asks.clone();
        let state = client.add_event_handler(move |event: AnySyncStateEvent, room: Room| {
            if event.event_type().to_string() == presence::MEMBER {
                let _ = came.send(Ask::Members(room.room_id().to_owned()));
            }
            async {}
        });
        let came = asks.clone();
        let keys = client.add_event_handler(
            move |_: AnyToDeviceEvent, raw: RawEvent, info: Option<EncryptionInfo>| {
                if let Some((room, key)) = presence::told_key(raw.get(), info.as_ref()) {
                    let _ = came.send(Ask::Key(room, key));
                }
                async {}
            },
        );
        let came = asks.clone();
        let sticky = rt::spawn(presence::watch(client.clone(), move |room| {
            came.send(Ask::Members(room)).is_ok()
        }));
        let (rooms, watched) = watch::channel(HashSet::new());
        let (outgoing, to_send) = mpsc::unbounded_channel();
        rt::spawn(send_all(client.clone(), to_send, asks.clone()));
        let calling = Calling {
            calls: legacy::Calls::new(own.clone(), device.clone()),
            rtc: rtc::Calls::new(own, device),
            there: HashMap::new(),
            leaving: HashMap::new(),
            client: client.clone(),
            events,
            asks: asks.clone(),
            outgoing,
            rooms,
            seen: VecDeque::new(),
            looking: HashMap::new(),
            ringing,
            rang,
        };
        Ok(Self {
            asks,
            rooms: watched,
            client,
            handlers: vec![timeline, state, keys],
            sticky,
            task: rt::spawn(calling.run(asked)),
        })
    }

    pub(crate) fn command(&self, command: CallCommand) {
        let _ = self.asks.send(Ask::Command(command));
    }

    /// Ends the calls there are, telling the other sides.
    pub(crate) async fn finish(&self) {
        for handler in &self.handlers {
            self.client.remove_event_handler(handler.clone());
        }
        self.sticky.abort();
        let (done, finished) = oneshot::channel();
        let _ = self.asks.send(Ask::Finish(done));
        if rt::time::timeout(FAREWELL, finished).await.is_err() {
            log::warn!("a call may not have ended for the other side");
        }
        self.task.abort();
    }
}

/// Waits for the key of a fresh event, which may be about a call and which
/// syncs apart from it.
fn unlock(room: Room, raw: Raw<AnySyncTimelineEvent>, came: mpsc::UnboundedSender<Ask>) {
    let Ok(envelope) = raw.deserialize_as_unchecked::<Envelope>() else {
        return;
    };
    if envelope.age() > FRESH {
        return;
    }
    rt::spawn(async move {
        let locked = TimelineEvent::from_plaintext(raw);
        let event = push::with_key(&room, &envelope.event_id, locked).await;
        if !push::encrypted(&event) {
            let _ = came.send(Ask::Came(room.room_id().to_owned(), event.raw().clone()));
        }
    });
}

struct Outgoing {
    call: CallId,
    room: OwnedRoomId,
    kind: &'static str,
    content: Value,
}

enum Send {
    Event(Outgoing),
    /// Everything before it went out.
    Flush(oneshot::Sender<()>),
}

/// Sends the events of all calls, one after the other, as their order
/// matters.
async fn send_all(
    client: Client,
    mut to_send: mpsc::UnboundedReceiver<Send>,
    asks: mpsc::UnboundedSender<Ask>,
) {
    while let Some(next) = to_send.recv().await {
        let one = match next {
            Send::Event(one) => one,
            Send::Flush(done) => {
                let _ = done.send(());
                continue;
            }
        };
        let sent = match client.get_room(&one.room) {
            Some(room) => room
                .send_raw(one.kind, one.content)
                .await
                .map(|sent| sent.response.event_id)
                .into_anyhow(),
            None => Err(anyhow::anyhow!("you are not in this room")),
        };
        if let Err(e) = &sent {
            log::warn!("call: sending {}: {e:#}", one.kind);
        }
        let _ = asks.send(Ask::Sent(one.call, one.kind, said(sent)));
    }
}

/// What went wrong, for the user.
fn said<T>(done: Result<T>) -> Result<T, String> {
    done.map_err(|e| format!("{e:#}"))
}

struct Calling {
    /// Calls between two whose devices connect to each other.
    calls: legacy::Calls,
    /// Calls through media servers.
    rtc: rtc::Calls,
    /// The calls through media servers this device says it is in.
    there: HashMap<CallId, (OwnedRoomId, Presence)>,
    /// The rooms whose call it is leaving.
    leaving: HashMap<OwnedRoomId, oneshot::Receiver<()>>,
    client: Client,
    events: EventSink,
    asks: mpsc::UnboundedSender<Ask>,
    outgoing: mpsc::UnboundedSender<Send>,
    rooms: watch::Sender<HashSet<OwnedRoomId>>,
    /// Events may sync again, such as when their room is subscribed to.
    seen: VecDeque<OwnedEventId>,
    /// Rooms whose latest events are being looked up, with what came
    /// meanwhile.
    looking: HashMap<OwnedRoomId, Vec<Raw<AnySyncTimelineEvent>>>,
    /// The rooms whose calls ring, for the next run.
    ringing: RingingCalls,
    /// Those of the last run.
    rang: Vec<OwnedRoomId>,
}

impl Calling {
    async fn run(mut self, mut asked: mpsc::UnboundedReceiver<Ask>) {
        // Calls that went on before Anemo started.
        for room in self.client.joined_rooms() {
            if room.has_active_room_call() {
                let _ = self.asks.send(Ask::Members(room.room_id().to_owned()));
            }
        }
        for room in std::mem::take(&mut self.rang) {
            if let Some(room) = self.client.get_room(&room) {
                self.look(room, Vec::new());
            }
        }
        loop {
            self.carry_out();
            let due = [self.calls.deadline(), self.rtc.deadline()];
            let wait = (due.into_iter().flatten().min()).map(|at| (at - now_ms()).max(0));
            tokio::select! {
                ask = asked.recv() => match ask {
                    Some(Ask::Finish(done)) => {
                        for call in self.calls.ids() {
                            self.calls.leave(&call);
                        }
                        for call in self.rtc.ids() {
                            self.rtc.leave(&call);
                        }
                        self.carry_out();
                        futures_util::future::join_all(self.leaving.into_values()).await;
                        let _ = self.outgoing.send(Send::Flush(done));
                        return;
                    }
                    Some(ask) => self.answer(ask).await,
                    None => return,
                },
                () = async {
                    match wait {
                        Some(ms) => rt::time::sleep(Duration::from_millis(ms as u64)).await,
                        None => std::future::pending().await,
                    }
                } => {
                    self.calls.on_time(now_ms());
                    self.rtc.on_time(now_ms());
                }
            }
        }
    }

    fn carry_out(&mut self) {
        // Those of media servers come first, as they may turn out to be
        // legacy ones.
        let mut told = Vec::new();
        for one in self.rtc.take() {
            match one {
                rtc::Do::Tell(event) => told.push(event),
                one => self.carry_out_rtc(one, &mut told),
            }
        }
        for one in self.calls.take() {
            match one {
                legacy::Do::Tell(event) => told.push(event),
                legacy::Do::Send {
                    call,
                    room,
                    kind,
                    content,
                } => self.send(call, room, kind, content),
                legacy::Do::Servers(call) => {
                    let (client, asks) = (self.client.clone(), self.asks.clone());
                    rt::spawn(async move {
                        let _ = asks.send(Ask::Servers(call, turn_servers(&client).await));
                    });
                }
            }
        }
        // What rang and ended while this device was away rings no more.
        let ended = told.iter().filter_map(|event| match event {
            CallEvent::Ended { call, .. } => Some(call),
            _ => None,
        });
        let ended: HashSet<CallId> = ended.cloned().collect();
        let unheard = told.iter().filter_map(|event| match event {
            CallEvent::Incoming(call) if ended.contains(&call.call) => Some(call.call.clone()),
            _ => None,
        });
        let unheard: HashSet<CallId> = unheard.collect();
        for event in told {
            if !event.call().is_some_and(|call| unheard.contains(call)) {
                self.events.send(event);
            }
        }
        // While a room is looked up, it may turn out to ring still.
        if self.looking.is_empty() {
            let ringing = self.calls.ringing();
            let ringing: Vec<&RoomId> = ringing.chain(self.rtc.ringing().map(|r| &**r)).collect();
            self.ringing.set(&ringing);
        }
        let rooms = self.calls.rooms().map(ToOwned::to_owned);
        let rooms: HashSet<OwnedRoomId> = rooms.chain(self.rtc.rooms().cloned()).collect();
        self.rooms.send_if_modified(|before| {
            let changed = *before != rooms;
            *before = rooms;
            changed
        });
    }

    fn send(&self, call: CallId, room: OwnedRoomId, kind: &'static str, content: Value) {
        let _ = self.outgoing.send(Send::Event(Outgoing {
            call,
            room,
            kind,
            content,
        }));
    }

    /// Does what a call through a media server needs, without waiting for it.
    fn carry_out_rtc(&mut self, one: rtc::Do, told: &mut Vec<CallEvent>) {
        let (client, asks) = (self.client.clone(), self.asks.clone());
        match one {
            rtc::Do::Tell(event) => told.push(event),
            rtc::Do::Send {
                call,
                room,
                kind,
                content,
            } => self.send(call, room, kind, content),
            rtc::Do::Find { call, room } => {
                rt::spawn(async move {
                    let found = match client.get_room(&room) {
                        Some(room) => presence::find(&room).await,
                        None => Err(anyhow::anyhow!("you are not in this room")),
                    };
                    let _ = asks.send(Ask::Found(call, said(found)));
                });
            }
            rtc::Do::Direct { call, room, video } => self.calls.start(call, room, None, video),
            rtc::Do::Token {
                call,
                room,
                transport,
                sends,
            } => {
                rt::spawn(async move {
                    let got = presence::token(&client, &room, &transport, sends).await;
                    if let Err(e) = &got {
                        log::warn!("call: a media server's token: {e:#}");
                    }
                    let _ = asks.send(Ask::Token(call, transport, said(got)));
                });
            }
            rtc::Do::Enter {
                call,
                room,
                transport,
                video,
            } => {
                let Some(room) = client.get_room(&room) else {
                    return;
                };
                let id = call.clone();
                let entered = move |event| {
                    let _ = asks.send(Ask::Entered(id, said(event)));
                };
                let id = room.room_id().to_owned();
                let earlier = self.leaving.remove(&id);
                let presence = Presence::enter(room, transport, video, earlier, entered);
                self.there.insert(call, (id, presence));
            }
            rtc::Do::Leave(call) => {
                if let Some((room, presence)) = self.there.remove(&call) {
                    self.leaving.insert(room, presence.leave());
                }
            }
            rtc::Do::TellKey { call, to, content } => {
                rt::spawn(async move {
                    let done = presence::tell_key(&client, &to, &content).await;
                    if let Err(e) = &done {
                        log::warn!("call: telling the others the key: {e:#}");
                    }
                    let _ = asks.send(Ask::ToldKey(call, done.is_ok()));
                });
            }
            rtc::Do::Look(room) => {
                if let Some(room) = client.get_room(&room) {
                    self.look(room, Vec::new());
                }
            }
        }
    }

    /// Looks up a room's latest events; `raw` came already.
    fn look(&mut self, room: Room, raw: Vec<Raw<AnySyncTimelineEvent>>) {
        self.looking
            .entry(room.room_id().to_owned())
            .or_default()
            .extend(raw);
        let asks = self.asks.clone();
        rt::spawn(async move {
            let found = latest(&room).await;
            let _ = asks.send(Ask::Looked(room.room_id().to_owned(), found));
        });
    }

    async fn answer(&mut self, ask: Ask) {
        let now = now_ms();
        match ask {
            Ask::Command(command) => self.command(command, now),
            Ask::Came(room, raw) => self.came(room, raw).await,
            Ask::Looked(room, events) => {
                let meanwhile = self.looking.remove(&room).unwrap_or_default();
                for raw in events.into_iter().chain(meanwhile) {
                    self.take_in(&room, raw, true).await;
                }
            }
            Ask::Servers(call, servers) => self.calls.servers(&call, servers),
            Ask::Sent(call, kind, sent) => match (kind, sent) {
                (rtc::NOTICE, sent) => self.rtc.rang(&call, sent),
                (kind, Err(why)) => self.calls.send_failed(&call, kind, why),
                (_, Ok(_)) => {}
            },
            Ask::Members(id) => match self.client.get_room(&id) {
                Some(room) if room.state() == RoomState::Joined => {
                    let members = presence::members(&room).await;
                    self.rtc.members(&id, members, now_ms());
                }
                _ => self.rtc.left(&id),
            },
            Ask::Found(call, found) => self.rtc.found(&call, found),
            Ask::Token(call, transport, got) => self.rtc.token(&call, &transport, got, now),
            Ask::Entered(call, event) => self.rtc.entered(&call, event, now),
            Ask::Key(room, key) => self.rtc.key(&room, key),
            Ask::ToldKey(call, ok) => self.rtc.told_key(&call, ok, now),
            Ask::Finish(_) => {}
        }
    }

    fn command(&mut self, command: CallCommand, now: i64) {
        match command {
            CallCommand::Start {
                call,
                conversation,
                video,
                legacy,
            } => match OwnedRoomId::try_from(conversation.0.as_str()) {
                Ok(room) => self.rtc.start(call, room, video, legacy),
                Err(e) => {
                    self.events.send(CallEvent::Ended {
                        call,
                        reason: CallEnd::Failed(e.to_string()),
                    });
                }
            },
            CallCommand::Accept(call) if self.rtc.has(&call) => self.rtc.accept(&call),
            CallCommand::Accept(call) => self.calls.accept(&call),
            CallCommand::Decline(call) if self.rtc.has(&call) => self.rtc.decline(&call),
            CallCommand::Decline(call) => self.calls.decline(&call),
            CallCommand::Describe { call, description } => {
                self.calls.describe(&call, description, now)
            }
            CallCommand::Candidates {
                call,
                candidates,
                last,
            } => self.calls.add_candidates(&call, candidates, last, now),
            CallCommand::SetSending {
                call,
                sound,
                pictures,
                screen,
            } => self.calls.set_sending(&call, sound, pictures, screen),
            CallCommand::HangUp { call, .. } if self.rtc.has(&call) => self.rtc.hang_up(&call),
            CallCommand::HangUp { call, failed } => self.calls.hang_up(&call, failed),
        }
    }

    async fn came(&mut self, room: OwnedRoomId, raw: Raw<AnySyncTimelineEvent>) {
        if let Some(meanwhile) = self.looking.get_mut(&room) {
            meanwhile.push(raw);
            return;
        }
        self.take_in(&room, raw, false).await;
    }

    /// `looked` says that no more is to be found out about it.
    async fn take_in(&mut self, id: &OwnedRoomId, raw: Raw<AnySyncTimelineEvent>, looked: bool) {
        let Ok(event) = raw.deserialize_as_unchecked::<Envelope>() else {
            return;
        };
        if event.leaves() {
            if let Some(user) = event.state_key.as_deref()
                && let Ok(user) = <&matrix_sdk::ruma::UserId>::try_from(user)
            {
                self.calls.left(id, user);
            }
            let _ = self.asks.send(Ask::Members(id.clone()));
            return;
        }
        if !event.is_call() || event.age() > FRESH || self.seen.contains(&event.event_id) {
            return;
        }
        let Some(room) = self.client.get_room(id) else {
            return;
        };
        let notice = rtc::is_notice(&event.kind);
        // The room list syncs only the latest event of each room, so an
        // invitation with others right after it does not come by itself.
        if !notice && self.calls.misses_invite(&event.kind, &event.content) {
            if !looked {
                self.look(room, vec![raw]);
            }
            return;
        }
        if self.seen.len() == SEEN {
            self.seen.pop_front();
        }
        self.seen.push_back(event.event_id.clone());
        if self.client.is_user_ignored(&event.sender).await {
            return;
        }
        let rings = (notice || event.kind == legacy::INVITE) && between_two(&room).await;
        let name = match room.get_member_no_sync(&event.sender).await {
            Ok(Some(member)) => member.name().to_owned(),
            _ => event.sender.to_string(),
        };
        if notice {
            let notice = Notice {
                age: event.age(),
                event: event.event_id,
                room: id.clone(),
                sender: event.sender,
                name,
                kind: event.kind,
                content: event.content,
                two: rings,
            };
            return self.rtc.told(notice, now_ms());
        }
        let told = Told {
            room: id.clone(),
            name,
            age: event.age(),
            sender: event.sender,
            kind: event.kind,
            content: event.content,
            rings,
        };
        self.calls.told(told, now_ms());
    }
}

/// Everyone else in the room.
async fn others(room: &Room) -> Result<Vec<OwnedUserId>> {
    let members = room.members(RoomMemberships::JOIN).await.into_anyhow()?;
    Ok(members
        .iter()
        .map(|member| member.user_id().to_owned())
        .filter(|user| user != room.own_user_id())
        .collect())
}

/// Whether anyone calling there means the user.
pub(crate) async fn between_two(room: &Room) -> bool {
    room.is_public() != Some(true)
        && (room.joined_members_count() <= 2 || room.is_direct().await.unwrap_or(false))
}

/// The latest events of a room, oldest first.
async fn latest(room: &Room) -> Vec<Raw<AnySyncTimelineEvent>> {
    let mut options = MessagesOptions::backward();
    options.limit = UInt::from(LOOKED_AT);
    match room.messages(options).await {
        Ok(page) => page
            .chunk
            .into_iter()
            .rev()
            .map(|event| event.raw().clone())
            .collect(),
        Err(e) => {
            log::warn!("call: looking for its invitation: {e}");
            Vec::new()
        }
    }
}

/// What the homeserver offers to connect calls.
async fn turn_servers(client: &Client) -> Vec<IceServer> {
    match client.send(get_turn_server_info::v3::Request::new()).await {
        Ok(found) if !found.uris.is_empty() => vec![IceServer {
            urls: found.uris,
            username: found.username,
            credential: found.password,
        }],
        Ok(_) => Vec::new(),
        Err(e) => {
            log::info!("call: the server helps with no connections: {e}");
            Vec::new()
        }
    }
}
