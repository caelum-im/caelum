// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Calls between two over Jingle (XEP-0166, 0167), which ring first with
//! messages that reach all of a person's devices (XEP-0353): what to tell
//! the other side and the UI as things happen. It does nothing itself, so it
//! can be tested; [`super`] carries it out.

use std::collections::HashMap;

use caelum_core::{
    CallDescription, CallEnd, CallEvent, CallId, ConversationId, IceCandidate, IceServer,
    IncomingCall, KeyTrust, SdpKind, Voucher,
};
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;

use super::sdp::{self, Content, Credentials, NS_ICE, NS_JINGLE, NS_RTP, Role};
use super::seal::{self, Seal};

pub const NS_MESSAGE: &str = "urn:xmpp:jingle-message:0";
const NS_INFO: &str = "urn:xmpp:jingle:apps:rtp:info:1";
const NS_ERRORS: &str = "urn:xmpp:jingle:errors:1";

/// What a request that offers to start over goes by here (see
/// [`request_name`]).
const RESTART: &str = "ice-restart";

/// How long the other side rings, in milliseconds.
const RING: i64 = 60_000;
/// How long this side rings at most: the other gives up before.
const RING_HERE: i64 = 90_000;
/// How long the two devices may take to agree once someone answered.
const AGREE: i64 = 30_000;
/// How long the key of the other side's OMEMO device may take to come.
const KEY: i64 = 5_000;

/// What the user is told where OMEMO should have protected a fingerprint.
const NOT_SEALED: &str = "The call was ended, as its encryption could not be checked: \
     someone between the two sides may have wanted to listen in.";

/// What is to be done.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Do {
    Tell(CallEvent),
    /// Send a message of type chat with this and a store hint.
    Message {
        to: Jid,
        payload: Element,
    },
    /// Send an IQ set, and say with [`Calls::refused`] if it fails.
    Ask {
        call: CallId,
        to: Jid,
        payload: Element,
        /// The OMEMO device its fingerprints are to be encrypted for.
        seal: Option<u32>,
    },
    /// See that something can be encrypted for the other side's OMEMO
    /// device, answered by [`Calls::key`].
    Key {
        call: CallId,
        of: BareJid,
        device: u32,
    },
    /// Ask the other device what it supports, answered by
    /// [`Calls::takes_screen`] if it can take a screen beside the camera's
    /// pictures.
    Features {
        call: CallId,
        of: Jid,
    },
    /// Ask the server how to connect, answered by [`Calls::servers`].
    Servers(CallId),
}

/// Why a Jingle request is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    /// There is no such session.
    Unknown,
    /// This side is just asking for the same.
    TieBreak,
    /// It makes no sense.
    Bad,
    /// Not from someone who may call.
    NotAllowed,
}

impl Refusal {
    /// The more specific condition of Jingle's own (XEP-0166 §10).
    pub fn condition(self) -> Option<Element> {
        let name = match self {
            Self::Unknown => "unknown-session",
            Self::TieBreak => "tie-break",
            Self::Bad | Self::NotAllowed => return None,
        };
        Some(Element::builder(name, NS_ERRORS).build())
    }
}

/// Who says something about a call.
#[derive(Clone, Copy)]
pub(super) struct Caller<'a> {
    pub from: &'a Jid,
    pub name: &'a str,
    /// The user knows them, so they may ring.
    pub known: bool,
    /// They may learn that this device is there.
    pub near: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// They ring until then.
    Proposed {
        until: i64,
    },
    /// This device rings until then.
    Ringing {
        until: i64,
    },
    /// Someone answered, and the two devices agree until then.
    Agreeing {
        until: i64,
    },
    On,
}

/// This side offered to start over looking for a way to the other.
struct Restarting {
    /// Its contents before, should that come to nothing.
    before: Vec<Content>,
    /// The other side knows of it.
    taken: bool,
    /// This side's addresses until then, and which contents they are for:
    /// they would make an answer of the offer.
    held: Vec<(usize, Element)>,
}

struct Call {
    role: Role,
    stage: Stage,
    /// The device it is with, or the person until that is known.
    peer: Jid,
    /// It rang with messages, which are also to say when it ends.
    announced: bool,
    /// The session is there for both.
    session: bool,
    /// The OMEMO device of the other side, which protects the fingerprints
    /// of both: from then on, none goes or is taken without.
    sealed_for: Option<u32>,
    /// Until when the session waits for that device's key.
    key_until: Option<i64>,
    /// How far the user trusts the device that the fingerprints came from.
    vouched: Option<KeyTrust>,
    /// The other side takes all contents over one connection.
    bundled: bool,
    ours: Vec<Content>,
    theirs: Vec<Content>,
    /// The names of the contents, in the order they were added.
    order: Vec<String>,
    /// Contents that this side, or the other, just added.
    adding: Vec<String>,
    asked: Vec<String>,
    /// Either side starts over looking for a way to the other.
    restarting: Option<Restarting>,
    asked_restart: bool,
    /// Whether the other side greets, once that is settled.
    their_setup: Option<&'static str>,
    /// The UI knows how to connect.
    connecting: bool,
    /// Their addresses from before.
    found: Vec<IceCandidate>,
    sound: bool,
    pictures: bool,
    screen: bool,
    their_sound: bool,
    their_pictures: bool,
    their_screen: bool,
}

impl Call {
    fn new(role: Role, stage: Stage, peer: Jid, pictures: bool) -> Self {
        Self {
            role,
            stage,
            peer,
            announced: true,
            session: false,
            sealed_for: None,
            key_until: None,
            vouched: None,
            bundled: true,
            ours: Vec::new(),
            theirs: Vec::new(),
            order: Vec::new(),
            adding: Vec::new(),
            asked: Vec::new(),
            restarting: None,
            asked_restart: false,
            their_setup: None,
            connecting: false,
            found: Vec::new(),
            sound: true,
            pictures,
            screen: false,
            their_sound: true,
            their_pictures: false,
            their_screen: false,
        }
    }

    /// Whether what this side sends in a content is on.
    fn is_on(&self, content: &Content) -> bool {
        // Without a content of its own, a screen takes the camera's place.
        let apart = self.ours.iter().any(Content::is_screen);
        if content.is_screen() {
            self.screen
        } else if content.is_video() {
            self.pictures || self.screen && !apart
        } else {
            self.sound
        }
    }

    /// The other side sends what it just described.
    fn note_theirs(&mut self, contents: &[Content]) {
        self.their_screen |= contents.iter().any(Content::is_screen);
        self.their_pictures |= contents.iter().any(|c| c.is_video() && !c.is_screen());
    }

    /// What the other side says, all together.
    fn their_sdp(&mut self) -> Option<String> {
        let order = &self.order;
        self.theirs
            .sort_by_key(|c| order.iter().position(|name| *name == c.name));
        sdp::to_sdp(&self.theirs, self.role.other(), self.bundled)
    }

    /// Whether this side waits for an answer to what it offered.
    fn offers(&self) -> bool {
        self.restarting.is_some() || !self.adding.is_empty()
    }

    /// Takes back what this side offered: the other side's offer stands.
    fn give_way(&mut self) {
        if let Some(restarting) = self.restarting.take() {
            self.ours = restarting.before;
        }
        let lost = std::mem::take(&mut self.adding);
        self.ours.retain(|c| !lost.contains(&c.name));
        self.order.retain(|name| !lost.contains(name));
    }

    /// What the other side is to be found by from now on, if a request says
    /// something new of that. Who takes each content over a connection of its
    /// own has several, and does not start over.
    fn new_credentials(&self, request: &Element) -> Option<Credentials> {
        if !self.bundled || self.stage != Stage::On {
            return None;
        }
        let mut transports = request
            .children()
            .filter_map(|content| content.get_child("transport", NS_ICE));
        let new = Credentials::of(transports.next()?)?;
        let known = |content: &Content| content.credentials().as_ref() == Some(&new);
        (!self.theirs.iter().any(known)).then_some(new)
    }

    fn note(&mut self, contents: &[Content]) {
        for content in contents {
            if !self.order.contains(&content.name) {
                self.order.push(content.name.clone());
            }
        }
    }
}

fn jingle(id: &CallId, action: &str) -> tokio_xmpp::minidom::ElementBuilder {
    Element::builder("jingle", NS_JINGLE)
        .attr(xml_ncname!("action").into(), action)
        .attr(xml_ncname!("sid").into(), id.0.as_str())
}

fn reason(condition: &str) -> Element {
    Element::builder("reason", NS_JINGLE)
        .append(Element::builder(condition, NS_JINGLE))
        .build()
}

/// One of XEP-0353's messages.
fn word(name: &str, id: &CallId) -> tokio_xmpp::minidom::ElementBuilder {
    Element::builder(name, NS_MESSAGE).attr(xml_ncname!("id").into(), id.0.as_str())
}

fn tie_break(name: &str, id: &CallId) -> Element {
    word(name, id)
        .append(reason("expired"))
        .append(Element::builder("tie-break", NS_MESSAGE))
        .build()
}

fn has_candidates(request: &Element) -> bool {
    let mut transports = request
        .children()
        .filter_map(|content| content.get_child("transport", NS_ICE));
    transports.any(|transport| transport.has_child("candidate", NS_ICE))
}

/// What a request does. One that tells how this side is found, but not
/// where, offers to start over, as in Conversations.
pub(super) fn request_name(request: &Element) -> &str {
    match request.attr("action").unwrap_or_default() {
        "transport-info" if !has_candidates(request) => RESTART,
        action => action,
    }
}

/// The contents of a Jingle request that are sound or pictures.
fn contents(jingle: &Element) -> Vec<Content> {
    jingle
        .children()
        .filter(|c| c.is("content", NS_JINGLE))
        .filter_map(Content::from_element)
        .collect()
}

/// The calls of an account.
#[derive(Default)]
pub(super) struct Calls {
    calls: HashMap<CallId, Call>,
    /// Those that are over, whose messages may still come.
    over: Vec<CallId>,
    todo: Vec<Do>,
}

impl Calls {
    /// What is to be done now.
    pub fn take(&mut self) -> Vec<Do> {
        std::mem::take(&mut self.todo)
    }

    pub fn ids(&self) -> Vec<CallId> {
        self.calls.keys().cloned().collect()
    }

    pub fn are_any(&self) -> bool {
        !self.calls.is_empty()
    }

    /// Whether this call rings here.
    pub fn rings(&self, id: &CallId) -> bool {
        let call = self.calls.get(id);
        call.is_some_and(|call| matches!(call.stage, Stage::Ringing { .. }))
    }

    fn tell(&mut self, event: CallEvent) {
        self.todo.push(Do::Tell(event));
    }

    fn message(&mut self, to: Jid, payload: Element) {
        self.todo.push(Do::Message { to, payload });
    }

    /// Sends a request of a session to the other device.
    fn ask(&mut self, id: &CallId, payload: Element) {
        if let Some(call) = self.calls.get(id) {
            self.todo.push(Do::Ask {
                call: id.clone(),
                to: call.peer.clone(),
                payload,
                seal: call.sealed_for,
            });
        }
    }

    fn forget(&mut self, id: &CallId) {
        self.calls.remove(id);
        if self.over.len() > 100 {
            self.over.drain(..50);
        }
        self.over.push(id.clone());
    }

    fn end(&mut self, id: &CallId, reason: CallEnd) {
        self.forget(id);
        let call = id.clone();
        self.tell(CallEvent::Ended { call, reason });
    }

    pub fn start(&mut self, id: CallId, to: BareJid, video: bool, now: i64) {
        let media = |media: &str| {
            Element::builder("description", NS_RTP).attr(xml_ncname!("media").into(), media)
        };
        let mut propose = word("propose", &id).append(media("audio"));
        if video {
            propose = propose.append(media("video"));
        }
        let stage = Stage::Proposed { until: now + RING };
        let to = Jid::from(to);
        self.message(to.clone(), propose.build());
        self.calls
            .insert(id.clone(), Call::new(Role::Initiator, stage, to, video));
        self.todo.push(Do::Servers(id));
    }

    /// The user takes the call. `device` is this side's for OMEMO.
    pub fn accept(&mut self, id: &CallId, device: Option<u32>, now: i64) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        if !matches!(call.stage, Stage::Ringing { .. }) {
            return;
        }
        call.stage = Stage::Agreeing { until: now + AGREE };
        if call.announced {
            let to = call.peer.clone();
            let proceed = word("proceed", id).append_all(device.map(seal::device_element));
            self.message(to, proceed.build());
        }
        self.todo.push(Do::Servers(id.clone()));
    }

    /// The server's answer to [`Do::Servers`].
    pub fn servers(&mut self, id: &CallId, servers: Vec<IceServer>) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        call.connecting = true;
        self.tell(CallEvent::Connect {
            call: id.clone(),
            servers,
        });
        self.describe_session(id);
    }

    /// Tells the UI what the caller offers, once both are ready.
    fn describe_session(&mut self, id: &CallId) {
        let call = self.calls.get_mut(id).expect("the call is there");
        let ready = call.connecting && call.role == Role::Responder && !call.theirs.is_empty();
        if !ready {
            return;
        }
        let Some(sdp) = call.their_sdp() else {
            return self.fail(id, "The other side's offer makes no sense.");
        };
        let found = std::mem::take(&mut call.found);
        self.described(id, SdpKind::Offer, sdp);
        self.tell_vouched(id);
        self.tell_sending(id);
        self.tell_found(id, found);
    }

    fn described(&mut self, id: &CallId, kind: SdpKind, sdp: String) {
        self.tell(CallEvent::Described {
            call: id.clone(),
            description: CallDescription { kind, sdp },
        });
    }

    fn tell_found(&mut self, id: &CallId, candidates: Vec<IceCandidate>) {
        if !candidates.is_empty() {
            let call = id.clone();
            self.tell(CallEvent::Candidates { call, candidates });
        }
    }

    fn tell_vouched(&mut self, id: &CallId) {
        let by = match self.calls[id].vouched {
            Some(trust) => Voucher::Key(trust),
            None => Voucher::Servers,
        };
        let call = id.clone();
        self.tell(CallEvent::Vouched { call, by });
    }

    fn tell_sending(&mut self, id: &CallId) {
        let call = &self.calls[id];
        self.todo.push(Do::Tell(CallEvent::Sending {
            call: id.clone(),
            sound: call.their_sound,
            pictures: call.their_pictures,
            screen: call.their_screen,
        }));
    }

    pub fn decline(&mut self, id: &CallId) {
        let Some(call) = self.calls.get(id) else {
            return;
        };
        if call.announced {
            let to = call.peer.clone();
            self.message(to, word("reject", id).append(reason("busy")).build());
        } else {
            let end = jingle(id, "session-terminate").append(reason("decline"));
            self.ask(id, end.build());
        }
        self.forget(id);
    }

    pub fn hang_up(&mut self, id: &CallId, failed: bool) {
        let why = if failed {
            "connectivity-error"
        } else {
            "success"
        };
        match self.calls.get(id).map(|call| call.stage) {
            None => {}
            Some(Stage::Ringing { .. }) => self.decline(id),
            Some(_) => self.say_goodbye(id, why),
        }
    }

    /// The app is about to close. What rings goes on on other devices.
    pub fn leave(&mut self, id: &CallId) {
        if !matches!(self.calls[id].stage, Stage::Ringing { .. }) {
            self.say_goodbye(id, "success");
        }
    }

    /// What asked them for a call came back.
    pub fn unreachable(&mut self, id: &CallId, from: &Jid, why: String) {
        let asked = self.calls.get(id).is_some_and(|call| {
            matches!(call.stage, Stage::Proposed { .. }) && call.peer.to_bare() == from.to_bare()
        });
        if asked {
            self.end(id, CallEnd::Failed(why));
        }
    }

    /// Ends a call for the other side.
    fn say_goodbye(&mut self, id: &CallId, why: &str) {
        let call = &self.calls[id];
        let peer = call.peer.clone();
        if matches!(call.stage, Stage::Proposed { .. }) {
            let retract = word("retract", id).append(reason("cancel")).build();
            self.message(Jid::from(peer.to_bare()), retract);
        } else {
            let announced = call.announced;
            if call.session {
                let end = jingle(id, "session-terminate").append(reason(why));
                self.ask(id, end.build());
            }
            if announced {
                self.message(peer, word("finish", id).append(reason(why)).build());
            }
        }
        self.forget(id);
    }

    fn fail(&mut self, id: &CallId, why: &str) {
        self.fail_for(id, "failed-application", why);
    }

    /// Ends the call, for a reason of Jingle's.
    fn fail_for(&mut self, id: &CallId, reason: &str, why: &str) {
        self.say_goodbye(id, reason);
        self.tell(CallEvent::Ended {
            call: id.clone(),
            reason: CallEnd::Failed(why.to_owned()),
        });
    }

    /// What this side offers or answers.
    pub fn describe(&mut self, id: &CallId, description: CallDescription, now: i64) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let role = call.role;
        let creators: HashMap<String, Role> = call
            .ours
            .iter()
            .chain(&call.theirs)
            .map(|c| (c.name.clone(), c.creator))
            .collect();
        let said = sdp::from_sdp(&description.sdp, role, |name| {
            creators.get(name).copied().unwrap_or(role)
        });
        let known = |name: &String| call.ours.iter().any(|c| c.name == *name);
        let new: Vec<Content> = said.iter().filter(|c| !known(&c.name)).cloned().collect();
        let first = call.ours.is_empty();
        call.note(&said);
        call.ours.extend(new.iter().cloned());
        match (description.kind, first) {
            (SdpKind::Offer, true) if role == Role::Initiator => self.initiate(id, now),
            (SdpKind::Answer, true) if role == Role::Responder => {
                call.stage = Stage::On;
                call.their_setup = match call.ours.first().and_then(Content::setup) {
                    Some("active") => Some("passive"),
                    _ => Some("active"),
                };
                let accept = Self::whole(id, "session-accept", &call.ours, call.bundled);
                self.ask(id, accept);
                self.say_sending(id);
                self.ask_features(id);
            }
            (SdpKind::Offer, false) if !new.is_empty() => {
                call.adding = new.iter().map(|c| c.name.clone()).collect();
                self.ask(id, Self::whole(id, "content-add", &new, false));
                // The camera's content may no longer have the screen.
                if new.iter().any(Content::is_screen) {
                    self.say_sending(id);
                }
            }
            (SdpKind::Offer, false) => {
                let new = said.first().and_then(Content::credentials);
                let known = call.ours.first().and_then(Content::credentials);
                if let Some(new) = new.filter(|new| Some(new) != known.as_ref())
                    && call.bundled
                    && call.stage == Stage::On
                {
                    self.offer_restart(id, &new, &said[0]);
                }
            }
            (SdpKind::Answer, false) if std::mem::take(&mut call.asked_restart) => {
                let Some(new) = said.first().and_then(Content::credentials) else {
                    return;
                };
                for content in &mut call.ours {
                    content.restart(&new, None);
                }
                let found: Vec<Element> = said[0].candidates().cloned().collect();
                // Without any it would be another offer. The next one found
                // is an answer as well.
                if !found.is_empty() {
                    let mut info = jingle(id, "transport-info");
                    let mut found = Some(found);
                    for content in &call.ours {
                        let found = found.take().unwrap_or_default();
                        info = info.append(content.with_candidates(found));
                    }
                    self.ask(id, info.build());
                }
            }
            (SdpKind::Answer, false) => {
                let asked = std::mem::take(&mut call.asked);
                let of: Vec<Content> = said
                    .into_iter()
                    .filter(|c| asked.contains(&c.name))
                    .collect();
                if !of.is_empty() {
                    self.ask(id, Self::whole(id, "content-accept", &of, false));
                }
            }
            _ => {}
        }
    }

    /// Offers to start over looking for a way to the other side.
    fn offer_restart(&mut self, id: &CallId, new: &Credentials, said: &Content) {
        let call = self.calls.get_mut(id).expect("the call is there");
        let before = match call.restarting.take() {
            Some(earlier) => earlier.before,
            None => call.ours.clone(),
        };
        for content in &mut call.ours {
            content.restart(new, None);
        }
        let info = jingle(id, "transport-info")
            .append_all(call.ours.iter().map(|c| c.with_candidates([])))
            .build();
        call.restarting = Some(Restarting {
            before,
            taken: false,
            held: said.candidates().map(|c| (0, c.clone())).collect(),
        });
        self.ask(id, info);
    }

    /// A request arrived at the other device.
    pub fn taken(&mut self, id: &CallId, request: &str) {
        let call = self.calls.get_mut(id).filter(|_| request == RESTART);
        let Some(restarting) = call.and_then(|call| call.restarting.as_mut()) else {
            return;
        };
        restarting.taken = true;
        for (at, candidate) in std::mem::take(&mut restarting.held) {
            self.tell_candidate(id, at, candidate);
        }
    }

    fn tell_candidate(&mut self, id: &CallId, content: usize, candidate: Element) {
        let content = &self.calls[id].ours[content];
        let info = jingle(id, "transport-info").append(content.with_candidates([candidate]));
        self.ask(id, info.build());
    }

    /// The other side offers to start over looking for a way to this one.
    fn restart_asked(&mut self, id: &CallId, new: &Credentials) -> Result<(), Refusal> {
        let call = self.calls.get_mut(id).expect("the call was found");
        if call.offers() && call.role == Role::Initiator {
            return Err(Refusal::TieBreak);
        }
        call.give_way();
        for content in &mut call.theirs {
            content.restart(new, Some("actpass"));
        }
        call.asked_restart = true;
        let sdp = call.their_sdp().ok_or(Refusal::Bad)?;
        self.described(id, SdpKind::Offer, sdp);
        Ok(())
    }

    /// A request with contents, `bundled` if it says that they share one
    /// connection.
    fn whole(id: &CallId, action: &str, contents: &[Content], bundled: bool) -> Element {
        let request = jingle(id, action);
        let request = if bundled {
            request.append(sdp::bundle(contents))
        } else {
            request
        };
        request
            .append_all(contents.iter().map(Content::to_element))
            .build()
    }

    /// Starts the session, once someone answered and the offer is there.
    fn initiate(&mut self, id: &CallId, now: i64) {
        let call = self.calls.get_mut(id).expect("the call is there");
        let ready = !call.ours.is_empty()
            && !call.session
            && call.key_until.is_none()
            && matches!(call.stage, Stage::Agreeing { .. });
        if !ready {
            return;
        }
        call.session = true;
        call.stage = Stage::Agreeing { until: now + AGREE };
        let initiate = Self::whole(id, "session-initiate", &call.ours, true);
        self.ask(id, initiate);
    }

    /// The answer to [`Do::Key`]. Without the key, the fingerprints go
    /// unprotected, as those of a side without OMEMO do.
    pub fn key(&mut self, id: &CallId, usable: bool, now: i64) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        if call.key_until.take().is_none() {
            return;
        }
        if !usable {
            call.sealed_for = None;
        }
        self.initiate(id, now);
    }

    /// Those who wait for the key of this device.
    pub fn wait_for_key(&self, of: &BareJid, device: u32) -> Vec<CallId> {
        let waiting = self.calls.iter().filter(|(_, call)| {
            call.key_until.is_some()
                && call.sealed_for == Some(device)
                && call.peer.to_bare() == *of
        });
        waiting.map(|(id, _)| id.clone()).collect()
    }

    /// The fingerprints of a request could not be protected.
    pub fn unsealed(&mut self, id: &CallId) {
        if self.calls.contains_key(id) {
            let why = "The call could not be protected with OMEMO.";
            self.fail_for(id, "security-error", why);
        }
    }

    pub fn add_candidates(&mut self, id: &CallId, found: Vec<IceCandidate>) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        for one in found {
            let Some(element) = sdp::candidate_element(&one.candidate) else {
                continue;
            };
            let named = |c: &Content| Some(&c.name) == one.mid.as_ref();
            let at = call.ours.iter().position(named).unwrap_or(0);
            let Some(content) = call.ours.get_mut(at) else {
                continue;
            };
            if !call.session {
                content.transport.append_child(element);
                continue;
            }
            match call.restarting.as_mut().filter(|r| !r.taken) {
                Some(restarting) => restarting.held.push((at, element)),
                None => {
                    let info = jingle(id, "transport-info");
                    let info = info.append(content.with_candidates([element]));
                    self.todo.push(Do::Ask {
                        call: id.clone(),
                        to: call.peer.clone(),
                        payload: info.build(),
                        // It has no fingerprint.
                        seal: None,
                    });
                }
            }
        }
    }

    /// Whether the microphone and the camera are on now, and a screen is
    /// shared.
    pub fn set_sending(&mut self, id: &CallId, sound: bool, pictures: bool, screen: bool) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        let on = |call: &Call| -> Vec<bool> { call.ours.iter().map(|c| call.is_on(c)).collect() };
        let before = on(call);
        (call.sound, call.pictures, call.screen) = (sound, pictures, screen);
        let now = on(call);
        if call.stage == Stage::On {
            self.say(id, |at| before[at] != now[at]);
        }
    }

    /// Says what is off from the start.
    fn say_sending(&mut self, id: &CallId) {
        let call = &self.calls[id];
        let off: Vec<bool> = call.ours.iter().map(|c| !call.is_on(c)).collect();
        self.say(id, |at| off[at]);
    }

    /// Says whether these contents, by their places, are on.
    fn say(&mut self, id: &CallId, which: impl Fn(usize) -> bool) {
        let call = &self.calls[id];
        let info: Vec<Element> = call
            .ours
            .iter()
            .enumerate()
            .filter_map(|(at, content)| {
                let name = if call.is_on(content) {
                    "unmute"
                } else {
                    "mute"
                };
                which(at).then(|| {
                    let what = Element::builder(name, NS_INFO)
                        .attr(xml_ncname!("creator").into(), content.creator.name())
                        .attr(xml_ncname!("name").into(), content.name.as_str());
                    jingle(id, "session-info").append(what).build()
                })
            })
            .collect();
        for one in info {
            self.ask(id, one);
        }
    }

    /// Finds out what the other device can take besides.
    fn ask_features(&mut self, id: &CallId) {
        let of = self.calls[id].peer.clone();
        let call = id.clone();
        self.todo.push(Do::Features { call, of });
    }

    /// The other device can take a screen beside the camera's pictures.
    pub fn takes_screen(&mut self, id: &CallId) {
        if self.calls.contains_key(id) {
            self.tell(CallEvent::TakesScreen(id.clone()));
        }
    }

    /// Gives up what took too long.
    pub fn on_time(&mut self, now: i64) {
        for id in self.ids() {
            match self.calls[&id].stage {
                Stage::Proposed { until } if until <= now => {
                    self.say_goodbye(&id, "cancel");
                    self.tell(CallEvent::Ended {
                        call: id.clone(),
                        reason: CallEnd::NoAnswer,
                    });
                }
                Stage::Ringing { until } if until <= now => self.end(&id, CallEnd::Missed),
                Stage::Agreeing { until } if until <= now => {
                    self.fail(&id, "The other side's device stopped answering.");
                }
                _ => {}
            }
            let call = self.calls.get(&id);
            if call.is_some_and(|c| c.key_until.is_some_and(|until| until <= now)) {
                log::info!("xmpp call: the key of the other side's device did not come");
                self.key(&id, false, now);
            }
        }
    }

    /// One of XEP-0353's messages came, `age` milliseconds after it was
    /// sent. `mine` says that a device of the user sent it.
    pub fn heard(&mut self, who: Caller<'_>, mine: bool, said: &Element, age: i64, now: i64) {
        let Some(id) = said.attr("id").filter(|id| !id.is_empty()) else {
            return;
        };
        let id = CallId(id.to_owned());
        if said.name() == "propose" {
            if !mine {
                self.proposed(id, who, said, age, now);
            }
            return;
        }
        let Some(call) = self.calls.get_mut(&id) else {
            // What takes a call back may overtake it.
            if matches!(said.name(), "retract" | "finish" | "reject") {
                self.over.push(id);
            }
            return;
        };
        if mine {
            // Another device of the user took it or declined it. What this
            // one said comes back to no one.
            let took = matches!(said.name(), "proceed" | "accept" | "reject");
            if took && matches!(call.stage, Stage::Ringing { .. }) {
                self.end(&id, CallEnd::Elsewhere);
            }
            return;
        }
        if call.peer.to_bare() != who.from.to_bare() {
            return;
        }
        let proposed = matches!(call.stage, Stage::Proposed { .. });
        match said.name() {
            "ringing" if proposed => self.tell(CallEvent::Ringing(id)),
            "proceed" if proposed => {
                call.peer = who.from.clone();
                call.stage = Stage::Agreeing { until: now + AGREE };
                if let Some(device) = seal::device_of(said) {
                    call.sealed_for = Some(device);
                    call.key_until = Some(now + KEY);
                    let of = who.from.to_bare();
                    self.todo.push(Do::Key {
                        call: id,
                        of,
                        device,
                    });
                    return;
                }
                self.initiate(&id, now);
            }
            // The other call goes on instead (see `proposed`).
            "reject" if said.has_child("tie-break", NS_MESSAGE) => {}
            "reject" if proposed => self.end(&id, CallEnd::Declined),
            "retract" if matches!(call.stage, Stage::Ringing { .. }) => {
                self.end(&id, CallEnd::Missed);
            }
            "finish" if call.peer == *who.from || matches!(call.stage, Stage::Ringing { .. }) => {
                let missed = matches!(call.stage, Stage::Ringing { .. });
                let reason = if missed {
                    CallEnd::Missed
                } else {
                    CallEnd::HungUp
                };
                self.end(&id, reason);
            }
            _ => {}
        }
    }

    fn proposed(&mut self, id: CallId, who: Caller<'_>, said: &Element, age: i64, now: i64) {
        let media = |media: &str| {
            said.children()
                .any(|c| c.is("description", NS_RTP) && c.attr("media") == Some(media))
        };
        let left = RING_HERE - age.max(0);
        let new = !self.calls.contains_key(&id) && !self.over.contains(&id);
        if !new || !who.known || left <= 0 || !(media("audio") || media("video")) {
            return;
        }
        let peer = who.from.to_bare();
        // Both call each other: the lesser of the two goes on.
        let own = self.calls.iter().find(|(_, call)| {
            matches!(call.stage, Stage::Proposed { .. }) && call.peer.to_bare() == peer
        });
        let own = own.map(|(own, _)| own.clone());
        if let Some(own) = &own {
            if own.0 < id.0 {
                self.message(who.from.clone(), tie_break("reject", &id));
                self.over.push(id);
                return;
            }
            self.message(Jid::from(peer), tie_break("retract", own));
            self.forget(own);
        } else if who.near {
            self.message(who.from.clone(), word("ringing", &id).build());
        }
        let stage = Stage::Ringing { until: now + left };
        let call = Call::new(Role::Responder, stage, who.from.clone(), false);
        self.calls.insert(id.clone(), call);
        self.incoming(id, who, media("video"), own);
    }

    fn incoming(&mut self, id: CallId, who: Caller<'_>, video: bool, replaces: Option<CallId>) {
        self.tell(CallEvent::Incoming(IncomingCall {
            call: id,
            conversation: ConversationId(who.from.to_bare().to_string()),
            from: who.name.to_owned(),
            video,
            group: false,
            replaces,
        }));
    }

    /// Checks that the fingerprints of a request are as well protected as
    /// those before. Returns whether they are.
    fn is_as_sealed(call: &mut Call, seal: Seal) -> bool {
        match (seal, call.sealed_for) {
            (Seal::Open, None) => true,
            (Seal::By { device, trust }, before) if before.is_none_or(|b| b == device) => {
                call.sealed_for = Some(device);
                call.vouched = Some(trust);
                true
            }
            _ => false,
        }
    }

    /// A request of a session came, whose fingerprints were protected as
    /// `seal` says. If it is refused, the sender is to be told so, and
    /// otherwise that it came.
    pub fn asked(
        &mut self,
        who: Caller<'_>,
        request: &Element,
        seal: Seal,
        now: i64,
    ) -> Result<(), Refusal> {
        let id = CallId(request.attr("sid").ok_or(Refusal::Bad)?.to_owned());
        let action = request.attr("action").ok_or(Refusal::Bad)?;
        let contents = contents(request);
        let bundled = sdp::is_bundled(request);
        if action == "session-initiate" {
            return self.offered(id, who, contents, bundled, seal, now);
        }
        let call = self.calls.get_mut(&id).ok_or(Refusal::Unknown)?;
        if call.peer != *who.from {
            return Err(Refusal::Unknown);
        }
        let describes = matches!(action, "session-accept" | "content-add" | "content-accept");
        if describes && call.session && !Self::is_as_sealed(call, seal) {
            self.fail_for(&id, "security-error", NOT_SEALED);
            return Ok(());
        }
        match action {
            "session-accept" if call.role == Role::Initiator && call.session => {
                if contents.is_empty() {
                    return Err(Refusal::Bad);
                }
                call.stage = Stage::On;
                call.bundled = bundled;
                call.note_theirs(&contents);
                call.their_setup = match contents[0].setup() {
                    Some("passive") => Some("passive"),
                    _ => Some("active"),
                };
                call.theirs = contents;
                self.answered(&id)?;
                self.tell_vouched(&id);
                self.tell_sending(&id);
                self.say_sending(&id);
                self.ask_features(&id);
            }
            "session-terminate" => {
                let ringing = matches!(call.stage, Stage::Ringing { .. });
                let why = request.get_child("reason", NS_JINGLE);
                let why = why.and_then(|r| r.children().next().map(Element::name));
                let reason = match why {
                    _ if ringing => CallEnd::Missed,
                    Some("busy") => CallEnd::Busy,
                    Some("decline") => CallEnd::Declined,
                    Some("success" | "cancel" | "gone" | "timeout" | "expired") | None => {
                        CallEnd::HungUp
                    }
                    Some("security-error") => CallEnd::Failed(
                        "The other side could not check that nobody listens in.".into(),
                    ),
                    Some(_) => CallEnd::Failed("The call failed on the other side.".into()),
                };
                self.end(&id, reason);
            }
            "transport-info" => {
                if let Some(new) = call.new_credentials(request) {
                    if !has_candidates(request) {
                        return self.restart_asked(&id, &new);
                    }
                    // Else they are of a start that is over.
                    if call.restarting.take().is_some() {
                        for content in &mut call.theirs {
                            content.restart(&new, None);
                        }
                        self.answered(&id)?;
                    }
                }
                let call = self.calls.get_mut(&id).expect("the call was found");
                let found: Vec<IceCandidate> = request
                    .children()
                    .filter(|c| c.is("content", NS_JINGLE))
                    .filter_map(|c| {
                        let name = c.attr("name")?;
                        Some((name, c.get_child("transport", NS_ICE)?))
                    })
                    .flat_map(|(name, transport)| {
                        transport
                            .children()
                            .filter_map(sdp::candidate_line)
                            .map(|candidate| IceCandidate {
                                candidate,
                                mid: Some(name.to_owned()),
                                line: None,
                            })
                    })
                    .collect();
                // Before the answer the UI has nowhere to put them.
                let waits = match call.role {
                    Role::Initiator => call.stage != Stage::On,
                    Role::Responder => !call.connecting,
                };
                if waits {
                    call.found.extend(found.into_iter().take(100));
                } else {
                    self.tell_found(&id, found);
                }
            }
            "content-add" if call.stage == Stage::On => {
                if call.offers() {
                    if call.role == Role::Initiator {
                        return Err(Refusal::TieBreak);
                    }
                    call.give_way();
                }
                let known = |c: &Content| call.order.contains(&c.name);
                if contents.is_empty() || contents.iter().any(known) {
                    return Err(Refusal::Bad);
                }
                call.asked = contents.iter().map(|c| c.name.clone()).collect();
                call.note(&contents);
                call.note_theirs(&contents);
                call.theirs.extend(contents);
                let sdp = call.their_sdp().ok_or(Refusal::Bad)?;
                self.described(&id, SdpKind::Offer, sdp);
                self.tell_sending(&id);
            }
            "content-accept" if !call.adding.is_empty() => {
                call.adding.clear();
                call.theirs.extend(contents);
                self.answered(&id)?;
            }
            "content-reject" if !call.adding.is_empty() => {
                // The connection still needs an answer to its offer.
                let refused = std::mem::take(&mut call.adding);
                let of = call.ours.iter().filter(|c| refused.contains(&c.name));
                call.theirs.extend(of.map(Content::refuse));
                self.answered(&id)?;
            }
            "session-info" => {
                for info in request.children() {
                    let on = match info.name() {
                        "mute" => false,
                        "unmute" => true,
                        "ringing" => {
                            self.tell(CallEvent::Ringing(id.clone()));
                            continue;
                        }
                        _ => continue,
                    };
                    let call = self.calls.get_mut(&id).expect("the call was found");
                    let of = call
                        .theirs
                        .iter()
                        .find(|c| Some(&*c.name) == info.attr("name"));
                    match of {
                        Some(of) if of.is_screen() => call.their_screen = on,
                        Some(of) if of.is_video() => call.their_pictures = on,
                        Some(_) => call.their_sound = on,
                        // It is about all of them.
                        None => {
                            call.their_pictures = on;
                            call.their_sound = on;
                            call.their_screen = on && call.theirs.iter().any(Content::is_screen);
                        }
                    }
                    if call.connecting {
                        self.tell_sending(&id);
                    }
                }
            }
            // Of no use here, but nothing is wrong with them.
            _ => {}
        }
        Ok(())
    }

    /// Tells the UI the other side's answer.
    fn answered(&mut self, id: &CallId) -> Result<(), Refusal> {
        let call = self.calls.get_mut(id).expect("the call was found");
        let mut sdp = call.their_sdp().ok_or(Refusal::Bad)?;
        // What they said when they offered leaves it to this side, which an
        // answer cannot.
        if let Some(setup) = call.their_setup {
            sdp = sdp.replace("a=setup:actpass", &format!("a=setup:{setup}"));
        }
        let found = std::mem::take(&mut call.found);
        self.described(id, SdpKind::Answer, sdp);
        self.tell_found(id, found);
        Ok(())
    }

    fn offered(
        &mut self,
        id: CallId,
        who: Caller<'_>,
        contents: Vec<Content>,
        bundled: bool,
        seal: Seal,
        now: i64,
    ) -> Result<(), Refusal> {
        if contents.is_empty() {
            return Err(Refusal::Bad);
        }
        let video = contents.iter().any(Content::is_video);
        match self.calls.get_mut(&id) {
            Some(call) => {
                let expected = call.role == Role::Responder
                    && !call.session
                    && call.peer == *who.from
                    && matches!(call.stage, Stage::Agreeing { .. });
                if !expected {
                    return Err(Refusal::Unknown);
                }
                call.session = true;
                if !Self::is_as_sealed(call, seal) {
                    self.fail_for(&id, "security-error", NOT_SEALED);
                    return Ok(());
                }
                call.bundled = bundled;
                call.note(&contents);
                call.note_theirs(&contents);
                call.theirs = contents;
                self.describe_session(&id);
            }
            // A client that does not ask with a message first.
            None => {
                if !who.known || self.over.contains(&id) {
                    return Err(Refusal::NotAllowed);
                }
                let stage = Stage::Ringing {
                    until: now + RING_HERE,
                };
                let mut call = Call::new(Role::Responder, stage, who.from.clone(), false);
                call.announced = false;
                call.session = true;
                if !Self::is_as_sealed(&mut call, seal) {
                    return Err(Refusal::Bad);
                }
                call.bundled = bundled;
                call.note(&contents);
                call.note_theirs(&contents);
                call.theirs = contents;
                self.calls.insert(id.clone(), call);
                if who.near {
                    let ringing = Element::builder("ringing", NS_INFO);
                    self.ask(&id, jingle(&id, "session-info").append(ringing).build());
                }
                self.incoming(id, who, video, None);
            }
        }
        Ok(())
    }

    /// The other device refused a request, or is gone.
    pub fn refused(&mut self, id: &CallId, action: &str, why: String) {
        let Some(call) = self.calls.get_mut(id) else {
            return;
        };
        match action {
            "session-initiate" | "session-accept" => self.end(id, CallEnd::Failed(why)),
            // The other side adds its own at the same time, which comes
            // next, or cannot.
            "content-add" => {
                log::info!("xmpp call: the other side takes no pictures: {why}");
                if call.adding.is_empty() {
                    return;
                }
                let refused = std::mem::take(&mut call.adding);
                call.ours.retain(|c| !refused.contains(&c.name));
                call.order.retain(|name| !refused.contains(name));
            }
            // As above.
            RESTART => {
                log::info!("xmpp call: the other side does not start over: {why}");
                if let Some(restarting) = call.restarting.take_if(|r| !r.taken) {
                    call.ours = restarting.before;
                }
            }
            _ => log::debug!("xmpp call: {action} was refused: {why}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sdp(names: &[(&str, &str)]) -> String {
        names
            .iter()
            .fold("v=0\r\n".to_owned(), |sdp, (name, media)| {
                sdp + &format!(
                    "m={media} 9 UDP/TLS/RTP/SAVPF 100\r\na=mid:{name}\r\na=ice-ufrag:u\r\n\
                     a=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\n\
                     a=rtpmap:100 x/48000\r\n"
                )
            })
    }

    const SOUND: &[(&str, &str)] = &[("0", "audio")];
    const BOTH: &[(&str, &str)] = &[("0", "audio"), ("1", "video")];

    /// Devices, and what goes between them.
    struct Net {
        sides: Vec<(Jid, Calls)>,
        events: Vec<Vec<CallEvent>>,
        /// The kinds of what was sent, and by whom.
        sent: Vec<(usize, String)>,
        known: bool,
        /// Whether a side's OMEMO key is there for the others.
        keys: bool,
        /// A server takes this from what it passes on.
        strips: bool,
    }

    /// The OMEMO device of a side.
    fn omemo(side: usize) -> u32 {
        side as u32 + 1
    }

    impl Net {
        fn new(devices: &[&str]) -> Self {
            Self {
                sides: devices
                    .iter()
                    .map(|jid| (Jid::new(jid).unwrap(), Calls::default()))
                    .collect(),
                events: vec![Vec::new(); devices.len()],
                sent: Vec::new(),
                known: true,
                keys: true,
                strips: false,
            }
        }

        fn two() -> Self {
            Self::new(&["ann@x.org/a", "bob@x.org/b"])
        }

        fn settle(&mut self) {
            loop {
                let mut busy = false;
                for side in 0..self.sides.len() {
                    for todo in self.sides[side].1.take() {
                        busy = true;
                        self.carry(side, todo);
                    }
                }
                if !busy {
                    return;
                }
            }
        }

        fn carry(&mut self, side: usize, todo: Do) {
            let from = self.sides[side].0.clone();
            let who = Caller {
                from: &from,
                name: from.node().unwrap().as_str(),
                known: self.known,
                near: self.known,
            };
            match todo {
                Do::Tell(event) => self.events[side].push(event),
                Do::Servers(id) => self.sides[side].1.servers(&id, Vec::new()),
                Do::Features { call, .. } => self.sides[side].1.takes_screen(&call),
                Do::Message { to, payload } => {
                    self.sent.push((side, payload.name().to_owned()));
                    for (ix, (jid, calls)) in self.sides.iter_mut().enumerate() {
                        let mine = jid.to_bare() == from.to_bare();
                        // The servers copy each message to all devices.
                        if ix != side && (mine || jid.to_bare() == to.to_bare()) {
                            calls.heard(who, mine, &payload, 0, 0);
                        }
                    }
                }
                Do::Key { call, .. } => {
                    let keys = self.keys;
                    self.sides[side].1.key(&call, keys, 0);
                }
                Do::Ask {
                    call,
                    to,
                    payload,
                    seal,
                } => {
                    let seal = match seal.filter(|_| !self.strips) {
                        Some(_) => Seal::By {
                            device: omemo(side),
                            trust: KeyTrust::Verified,
                        },
                        None => Seal::Open,
                    };
                    let action = request_name(&payload).to_owned();
                    self.sent.push((side, action.clone()));
                    let other = self.sides.iter_mut().find(|(jid, _)| *jid == to).unwrap();
                    if let Err(refusal) = other.1.asked(who, &payload, seal, 0) {
                        let why = format!("{refusal:?}");
                        self.sides[side].1.refused(&call, &action, why);
                    } else {
                        self.sides[side].1.taken(&call, &action);
                    }
                }
            }
        }

        fn events(&mut self, side: usize) -> Vec<CallEvent> {
            std::mem::take(&mut self.events[side])
        }

        fn call(&mut self, side: usize, to: &str, id: &str) -> CallId {
            let id = CallId(id.into());
            let to = BareJid::new(to).unwrap();
            self.sides[side].1.start(id.clone(), to, false, 0);
            self.settle();
            self.describe(side, &id, SdpKind::Offer, SOUND);
            id
        }

        fn describe(&mut self, side: usize, id: &CallId, kind: SdpKind, of: &[(&str, &str)]) {
            let sdp = sdp(of);
            let description = CallDescription { kind, sdp };
            self.sides[side].1.describe(id, description, 0);
            self.settle();
        }

        /// A call that both took.
        fn talking(&mut self) -> CallId {
            let id = self.call(0, "bob@x.org", "a");
            self.sides[1].1.accept(&id, None, 0);
            self.settle();
            self.describe(1, &id, SdpKind::Answer, SOUND);
            id
        }
    }

    fn described(events: &[CallEvent]) -> Vec<(SdpKind, usize)> {
        events
            .iter()
            .filter_map(|event| match event {
                CallEvent::Described { description, .. } => {
                    let sections = description.sdp.matches("\r\nm=").count();
                    Some((description.kind, sections))
                }
                _ => None,
            })
            .collect()
    }

    fn ended(events: &[CallEvent]) -> Option<&CallEnd> {
        events.iter().rev().find_map(|event| match event {
            CallEvent::Ended { reason, .. } => Some(reason),
            _ => None,
        })
    }

    fn found(name: &str) -> Vec<IceCandidate> {
        vec![IceCandidate {
            candidate: format!("candidate:{name} 1 udp 1 192.0.2.1 5000 typ host"),
            mid: Some("0".into()),
            line: Some(0),
        }]
    }

    #[test]
    fn a_call_rings_connects_and_ends() {
        let mut net = Net::two();
        let id = net.call(0, "bob@x.org", "a");
        net.sides[0].1.add_candidates(&id, found("early"));
        assert!(net.events(0).contains(&CallEvent::Ringing(id.clone())));
        assert!(matches!(&net.events(1)[..], [CallEvent::Incoming(call)]
            if call.from == "ann" && call.conversation.0 == "ann@x.org" && !call.video));
        net.sides[1].1.accept(&id, None, 0);
        net.settle();
        net.sides[0].1.add_candidates(&id, found("late"));
        net.settle();
        let events = net.events(1);
        assert_eq!(described(&events), [(SdpKind::Offer, 1)]);
        assert!(
            matches!(events.last(), Some(CallEvent::Candidates { candidates, .. })
            if candidates[0].candidate.starts_with("candidate:late "))
        );
        net.describe(1, &id, SdpKind::Answer, SOUND);
        assert_eq!(described(&net.events(0)), [(SdpKind::Answer, 1)]);
        let sent: Vec<(usize, &str)> = net.sent.iter().map(|(s, k)| (*s, &**k)).collect();
        assert_eq!(
            sent,
            [
                (0, "propose"),
                (1, "ringing"),
                (1, "proceed"),
                (0, "session-initiate"),
                (0, "transport-info"),
                (1, "session-accept"),
            ]
        );

        net.sides[1].1.set_sending(&id, false, false, false);
        net.settle();
        assert!(
            net.events(0)
                .iter()
                .any(|e| matches!(e, CallEvent::Sending { sound: false, .. }))
        );
        net.sides[1].1.hang_up(&id, false);
        net.settle();
        assert_eq!(ended(&net.events(0)), Some(&CallEnd::HungUp));
        assert!(net.sides.iter().all(|(_, calls)| calls.calls.is_empty()));
    }

    fn vouched(events: &[CallEvent]) -> Vec<Voucher> {
        let by = |event: &CallEvent| match event {
            CallEvent::Vouched { by, .. } => Some(*by),
            _ => None,
        };
        events.iter().filter_map(by).collect()
    }

    /// Two in a call whose devices have OMEMO.
    fn sealed(net: &mut Net) -> CallId {
        let id = net.call(0, "bob@x.org", "a");
        net.sides[1].1.accept(&id, Some(omemo(1)), 0);
        net.settle();
        net.describe(1, &id, SdpKind::Answer, SOUND);
        id
    }

    #[test]
    fn omemo_vouches_for_both_sides() {
        let mut net = Net::two();
        let id = sealed(&mut net);
        for side in [0, 1] {
            let events = net.events(side);
            assert_eq!(vouched(&events), [Voucher::Key(KeyTrust::Verified)]);
            assert_eq!(described(&events).len(), 1);
        }
        net.describe(1, &id, SdpKind::Offer, BOTH);
        net.describe(0, &id, SdpKind::Answer, BOTH);
        assert_eq!(described(&net.events(0)), [(SdpKind::Offer, 2)]);
        assert_eq!(described(&net.events(1)), [(SdpKind::Answer, 2)]);

        // Pictures that a server added, or took the protection from.
        net.strips = true;
        net.describe(
            1,
            &id,
            SdpKind::Offer,
            &[("0", "audio"), ("1", "video"), ("2", "video")],
        );
        for side in [0, 1] {
            assert!(matches!(ended(&net.events(side)), Some(CallEnd::Failed(_))));
        }
    }

    #[test]
    fn without_a_key_a_call_goes_on_and_says_so() {
        let mut net = Net::two();
        net.keys = false;
        sealed(&mut net);
        for side in [0, 1] {
            let events = net.events(side);
            assert_eq!(described(&events).len(), 1);
            assert_eq!(vouched(&events), [Voucher::Servers]);
            assert!(ended(&events).is_none());
        }
        // Nor does it wait for one for long.
        let mut net = Net::two();
        let id = net.call(0, "bob@x.org", "a");
        let from = Jid::new("bob@x.org/b").unwrap();
        let who = Caller {
            from: &from,
            name: "Bob",
            known: true,
            near: true,
        };
        let proceed = word("proceed", &id).append(seal::device_element(7)).build();
        let ann = &mut net.sides[0].1;
        ann.heard(who, false, &proceed, 0, 0);
        assert!(matches!(&ann.take()[..], [Do::Key { device: 7, .. }]));
        assert_eq!(ann.wait_for_key(&from.to_bare(), 7), [id]);
        ann.on_time(KEY);
        assert!(matches!(&ann.take()[..], [Do::Ask { seal: None, .. }]));
    }

    #[test]
    fn an_answer_has_to_be_as_protected_as_the_offer() {
        let answers = [
            Seal::Open,
            Seal::Broken,
            Seal::By {
                device: 9,
                trust: KeyTrust::Verified,
            },
        ];
        for seal in answers {
            let mut net = Net::two();
            let id = net.call(0, "bob@x.org", "a");
            net.sides[1].1.accept(&id, Some(omemo(1)), 0);
            net.settle();
            net.events(0);
            let answer = sdp::from_sdp(&sdp(SOUND), Role::Responder, |_| Role::Initiator);
            let accept = Calls::whole(&id, "session-accept", &answer, true);
            let from = Jid::new("bob@x.org/b").unwrap();
            let who = Caller {
                from: &from,
                name: "Bob",
                known: true,
                near: true,
            };
            net.sides[0].1.asked(who, &accept, seal, 0).unwrap();
            net.settle();
            let events = net.events(0);
            assert_eq!(described(&events), []);
            assert!(matches!(ended(&events), Some(CallEnd::Failed(_))));
        }
    }

    #[test]
    fn pictures_are_added_by_either_side_or_refused() {
        for side in [0, 1] {
            let mut net = Net::two();
            let id = net.talking();
            net.events(0);
            net.events(1);
            net.describe(side, &id, SdpKind::Offer, BOTH);
            let events = net.events(1 - side);
            assert_eq!(described(&events), [(SdpKind::Offer, 2)]);
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, CallEvent::Sending { pictures: true, .. }))
            );
            net.describe(1 - side, &id, SdpKind::Answer, BOTH);
            assert_eq!(described(&net.events(side)), [(SdpKind::Answer, 2)]);
        }

        let mut net = Net::two();
        let id = net.talking();
        net.sides[0].1.describe(
            &id,
            CallDescription {
                kind: SdpKind::Offer,
                sdp: sdp(BOTH),
            },
            0,
        );
        net.sides[0].1.take();
        net.events(0);
        let from = Jid::new("bob@x.org/b").unwrap();
        let who = Caller {
            from: &from,
            name: "Bob",
            known: true,
            near: true,
        };
        let no = jingle(&id, "content-reject").build();
        net.sides[0].1.asked(who, &no, Seal::Open, 0).unwrap();
        net.settle();
        assert!(
            matches!(&net.events(0)[..], [CallEvent::Described { description, .. }]
            if description.sdp.contains("m=video 0 "))
        );
    }

    #[test]
    fn a_screen_goes_beside_the_camera_or_in_its_place() {
        let mut net = Net::two();
        let id = net.talking();
        let takes = CallEvent::TakesScreen(id.clone());
        assert!(net.events(0).contains(&takes) && net.events(1).contains(&takes));
        net.describe(1, &id, SdpKind::Offer, BOTH);
        net.describe(0, &id, SdpKind::Answer, BOTH);
        let told = |net: &mut Net| {
            let events = net.events(0);
            let mut told = events.iter().rev().filter_map(|event| match event {
                CallEvent::Sending {
                    sound,
                    pictures,
                    screen,
                    ..
                } => Some((*sound, *pictures, *screen)),
                _ => None,
            });
            told.next()
        };
        net.sides[1].1.set_sending(&id, true, true, false);
        net.settle();
        net.sides[1].1.set_sending(&id, true, false, true);
        net.settle();
        assert_eq!(told(&mut net), Some((true, true, false)), "in its place");

        let screen = "m=video 9 UDP/TLS/RTP/SAVPF 100\r\na=mid:2\r\na=ice-ufrag:u\r\n\
                      a=ice-pwd:p\r\na=fingerprint:sha-256 AA\r\na=setup:actpass\r\n\
                      a=msid:caelum-screen x\r\na=sendonly\r\na=rtpmap:100 x/48000\r\n";
        let description = CallDescription {
            kind: SdpKind::Offer,
            sdp: sdp(BOTH) + screen,
        };
        net.sides[1].1.describe(&id, description, 0);
        net.settle();
        assert!(last_sdp(&net.events[0]).contains("a=msid:caelum-screen screen\r\na="));
        assert_eq!(told(&mut net), Some((true, false, true)), "beside it");
        net.sides[1].1.set_sending(&id, true, true, false);
        net.settle();
        assert_eq!(told(&mut net), Some((true, true, false)));
    }

    /// What a side says once it looks for the other anew.
    fn restart(kind: SdpKind, by: &str) -> CallDescription {
        let sdp = sdp(SOUND).replace("ice-ufrag:u", &format!("ice-ufrag:{by}"));
        let setup = match kind {
            SdpKind::Offer => "actpass",
            SdpKind::Answer => "passive",
        };
        CallDescription {
            kind,
            sdp: sdp.replace("actpass", setup)
                + &format!("a=candidate:{by} 1 udp 1 192.0.2.1 5000 typ host\r\n"),
        }
    }

    fn last_sdp(events: &[CallEvent]) -> &str {
        let mut sdps = events.iter().rev().filter_map(|event| match event {
            CallEvent::Described { description, .. } => Some(&*description.sdp),
            _ => None,
        });
        sdps.next().expect("a description")
    }

    #[test]
    fn either_side_starts_over() {
        for side in [0, 1] {
            let mut net = Net::two();
            let id = net.talking();
            net.sent.clear();
            net.events(0);
            net.events(1);
            net.sides[side]
                .1
                .describe(&id, restart(SdpKind::Offer, "new"), 0);
            net.sides[side].1.add_candidates(&id, found("late"));
            net.settle();
            let events = net.events(1 - side);
            assert_eq!(described(&events), [(SdpKind::Offer, 1)]);
            let offer = last_sdp(&events);
            assert!(offer.contains("a=ice-ufrag:new\r\n") && !offer.contains("a=candidate"));
            assert!(offer.contains("a=setup:actpass"));
            let told = events
                .iter()
                .filter(|e| matches!(e, CallEvent::Candidates { .. }));
            assert_eq!(told.count(), 2);

            net.sides[1 - side]
                .1
                .describe(&id, restart(SdpKind::Answer, "theirs"), 0);
            net.settle();
            let events = net.events(side);
            assert_eq!(described(&events), [(SdpKind::Answer, 1)]);
            let answer = last_sdp(&events);
            assert!(answer.contains("a=ice-ufrag:theirs\r\n"));
            assert!(!answer.contains("a=setup:actpass"));
            assert!(matches!(
                events.last(),
                Some(CallEvent::Candidates { candidates, .. }) if candidates.len() == 1
            ));
            assert!(
                net.sent
                    .iter()
                    .all(|(_, what)| { [RESTART, "transport-info"].contains(&what.as_str()) })
            );
            // What is found later is as good.
            net.sides[side].1.add_candidates(&id, found("later"));
            net.settle();
            assert_eq!(net.events(1 - side).len(), 1);
        }
    }

    #[test]
    fn both_start_over_at_once() {
        let mut net = Net::two();
        let id = net.talking();
        net.events(0);
        net.events(1);
        for (side, name) in [(1, "b"), (0, "a")] {
            let offer = restart(SdpKind::Offer, name);
            net.sides[side].1.describe(&id, offer, 0);
        }
        net.settle();
        assert_eq!(described(&net.events(0)), []);
        let events = net.events(1);
        assert_eq!(described(&events), [(SdpKind::Offer, 1)]);
        assert!(last_sdp(&events).contains("a=ice-ufrag:a\r\n"));
        let answer = restart(SdpKind::Answer, "c");
        net.sides[1].1.describe(&id, answer, 0);
        net.settle();
        assert_eq!(described(&net.events(0)), [(SdpKind::Answer, 1)]);
    }

    /// Dino has a connection for each content, and does not say otherwise.
    #[test]
    fn who_does_not_bundle_is_not_taken_to() {
        for bundles in [true, false] {
            let mut net = Net::two();
            let id = net.call(0, "bob@x.org", "a");
            let answer = sdp::from_sdp(&sdp(SOUND), Role::Responder, |_| Role::Initiator);
            let accept = Calls::whole(&id, "session-accept", &answer, bundles);
            let from = Jid::new("bob@x.org/b").unwrap();
            let who = Caller {
                from: &from,
                name: "Bob",
                known: true,
                near: true,
            };
            let ann = &mut net.sides[0].1;
            ann.heard(who, false, &word("proceed", &id).build(), 0, 0);
            ann.take();
            ann.asked(who, &accept, Seal::Open, 0).unwrap();
            assert!(matches!(&ann.take()[..], [
                Do::Tell(CallEvent::Described { description, .. }), ..
            ] if description.sdp.contains("a=group:BUNDLE 0\r\n") == bundles));
        }
    }

    #[test]
    fn both_add_pictures_at_once() {
        let mut net = Net::two();
        let id = net.talking();
        net.events(0);
        net.events(1);
        // The names are each side's own.
        for (side, name) in [(1, "b"), (0, "a")] {
            let of = &[("0", "audio"), (name, "video")][..];
            let description = CallDescription {
                kind: SdpKind::Offer,
                sdp: sdp(of),
            };
            net.sides[side].1.describe(&id, description, 0);
        }
        net.settle();
        assert_eq!(described(&net.events(0)), []);
        assert_eq!(described(&net.events(1)), [(SdpKind::Offer, 2)]);
        net.describe(1, &id, SdpKind::Answer, &[("0", "audio"), ("a", "video")]);
        assert_eq!(described(&net.events(0)), [(SdpKind::Answer, 2)]);
    }

    #[test]
    fn all_devices_ring_until_one_answers() {
        let mut net = Net::new(&["ann@x.org/a", "bob@x.org/phone", "bob@x.org/laptop"]);
        let id = net.call(0, "bob@x.org", "a");
        net.sides[1].1.accept(&id, None, 0);
        net.settle();
        assert_eq!(ended(&net.events(2)), Some(&CallEnd::Elsewhere));
        assert_eq!(described(&net.events(1)), [(SdpKind::Offer, 1)]);

        let id = net.call(0, "bob@x.org", "b");
        net.sides[2].1.decline(&id);
        net.settle();
        assert_eq!(ended(&net.events(0)), Some(&CallEnd::Declined));
        assert_eq!(ended(&net.events(1)), Some(&CallEnd::Elsewhere));
    }

    #[test]
    fn nobody_answers_or_the_caller_gives_up() {
        let mut net = Net::two();
        net.call(0, "bob@x.org", "a");
        net.sides[0].1.on_time(RING);
        net.settle();
        assert_eq!(ended(&net.events(0)), Some(&CallEnd::NoAnswer));
        assert_eq!(ended(&net.events(1)), Some(&CallEnd::Missed));

        let id = net.call(0, "bob@x.org", "b");
        net.sides[1].1.accept(&id, None, 0);
        net.sides[1].1.take();
        net.sides[1].1.on_time(AGREE);
        net.settle();
        assert!(matches!(ended(&net.events(1)), Some(CallEnd::Failed(_))));
    }

    #[test]
    fn strangers_do_not_ring_and_learn_nothing() {
        let mut net = Net::two();
        net.known = false;
        net.call(0, "bob@x.org", "a");
        assert_eq!(net.events(1), []);
        assert_eq!(net.sent, [(0, "propose".to_owned())]);

        // Nor do old proposals, or those already taken back.
        let from = Jid::new("ann@x.org/a").unwrap();
        let who = Caller {
            from: &from,
            name: "Ann",
            known: true,
            near: true,
        };
        let propose = |id: &str| {
            let audio =
                Element::builder("description", NS_RTP).attr(xml_ncname!("media").into(), "audio");
            word("propose", &CallId(id.into())).append(audio).build()
        };
        let mut calls = Calls::default();
        calls.heard(who, false, &propose("old"), RING_HERE, 0);
        let gone = word("retract", &CallId("gone".into())).build();
        calls.heard(who, false, &gone, 0, 0);
        calls.heard(who, false, &propose("gone"), 0, 0);
        assert_eq!(calls.take(), []);
    }

    #[test]
    fn those_who_call_each_other_at_once_get_one_call() {
        let mut net = Net::two();
        let ids = [CallId("b".into()), CallId("a".into())];
        for (side, to) in ["bob@x.org", "ann@x.org"].into_iter().enumerate() {
            let to = BareJid::new(to).unwrap();
            net.sides[side].1.start(ids[side].clone(), to, false, 0);
        }
        // Both are on their way before either arrives.
        let first: Vec<_> = net.sides.iter_mut().map(|(_, c)| c.take()).collect();
        for (side, todo) in first.into_iter().enumerate() {
            for one in todo {
                net.carry(side, one);
            }
        }
        net.settle();
        assert!(
            net.events(0)
                .iter()
                .any(|e| matches!(e, CallEvent::Incoming(call)
            if call.call == ids[1] && call.replaces == Some(ids[0].clone())))
        );
        assert!(
            !net.events(1)
                .iter()
                .any(|e| matches!(e, CallEvent::Incoming(_)))
        );
        net.describe(1, &ids[1], SdpKind::Offer, SOUND);
        net.sides[0].1.accept(&ids[1], None, 0);
        net.settle();
        net.describe(0, &ids[1], SdpKind::Answer, SOUND);
        assert_eq!(described(&net.events(1)), [(SdpKind::Answer, 1)]);
    }

    #[test]
    fn a_session_without_a_message_first_rings_too() {
        let mut net = Net::two();
        let id = CallId("direct".into());
        let offer = sdp::from_sdp(&sdp(BOTH), Role::Initiator, |_| Role::Initiator);
        let request = Calls::whole(&id, "session-initiate", &offer, true);
        let from = Jid::new("ann@x.org/a").unwrap();
        let mut who = Caller {
            from: &from,
            name: "Ann",
            known: false,
            near: false,
        };
        let bob = &mut net.sides[1].1;
        assert_eq!(
            bob.asked(who, &request, Seal::Open, 0),
            Err(Refusal::NotAllowed)
        );
        (who.known, who.near) = (true, true);
        assert_eq!(bob.asked(who, &request, Seal::Open, 0), Ok(()));
        assert!(matches!(&bob.take()[..], [
            Do::Ask { .. },
            Do::Tell(CallEvent::Incoming(call)),
        ] if call.video));
        bob.accept(&id, None, 0);
        assert_eq!(
            bob.take(),
            [Do::Servers(id.clone())],
            "no message to answer with"
        );
        bob.decline(&id);
        assert!(matches!(&bob.take()[..], [Do::Ask { payload, .. }]
            if payload.attr("action") == Some("session-terminate")));
        let end = jingle(&id, "session-terminate").build();
        assert_eq!(bob.asked(who, &end, Seal::Open, 0), Err(Refusal::Unknown));
    }
}
