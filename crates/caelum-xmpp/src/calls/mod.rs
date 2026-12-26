// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Voice and video calls: carries what the two sides of a call agree on
//! between the UI and the other side's device, over Jingle.

mod jingle;
mod record;
mod sdp;
mod seal;

use std::collections::HashMap;

use anyhow::{Context as _, Result, bail};
use caelum_core::{
    AccountId, CallCommand, CallEnd, CallEvent, CallId, ConversationId, IceServer, RingingCalls,
    Storage, net::Leaving, now_ms,
};
use caelum_omemo::Version;
use tokio_xmpp::Stanza;
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::{Namespace, xml_ncname};
use tokio_xmpp::parsers::delay::Delay;
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::message::{Id as MessageId, Message as XmppMessage, MessageType};
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, ErrorType, StanzaError};

use self::jingle::{Caller, Do, Refusal};
pub(crate) use self::record::{CallSaid, is_about_call, said};
pub(crate) use self::sdp::NS_JINGLE;
use self::seal::Seal;
use crate::parse::{Envelope, Unwrapped};
use crate::{Session, hint, iq_get, iq_set, pm, reason, result_to};

/// The servers that calls go through (XEP-0215).
const NS_SERVICES: &str = "urn:xmpp:extdisco:2";
const NS_DISCO_INFO: &str = "http://jabber.org/protocol/disco#info";
/// Starts the ids of the messages that ask for a call, as they do in other
/// clients.
const PROPOSAL: &str = "jm-propose-";
/// How long the server may take to say how to connect, passwords included,
/// in milliseconds.
const SERVERS: i64 = 5_000;

/// How many passwords to ask for at most.
const MOST_PASSWORDS: usize = 8;

/// What clients that can take calls support.
pub(crate) const FEATURES: [&str; 14] = [
    sdp::NS_JINGLE,
    sdp::NS_RTP,
    "urn:xmpp:jingle:apps:rtp:audio",
    "urn:xmpp:jingle:apps:rtp:video",
    sdp::NS_ICE,
    sdp::NS_DTLS,
    sdp::NS_FEEDBACK,
    sdp::NS_EXTENSIONS,
    sdp::NS_SOURCES,
    sdp::NS_GROUPING,
    sdp::NS_CATEGORY,
    "urn:ietf:rfc:5888",
    "urn:ietf:rfc:5576",
    jingle::NS_MESSAGE,
];

pub(crate) enum CallIq {
    /// How to connect for a call.
    Servers(CallId),
    /// The password of one of the servers for that.
    Credentials(CallId),
    /// A request to the other device, by what it does.
    Request(CallId, String),
    /// What the other device supports.
    Features(CallId),
}

/// What the server said of how to connect for a call.
struct Services {
    /// When it was asked, in milliseconds.
    asked: i64,
    /// Its `<services/>`, once it is there.
    known: Option<Element>,
    /// How many passwords are still to come.
    waits: usize,
}

pub(crate) struct CallSession {
    calls: jingle::Calls,
    /// What calls wait for before they connect.
    services: HashMap<CallId, Services>,
    pub(crate) iqs: HashMap<String, CallIq>,
    /// What came before the roster, which says who may ring.
    waiting: Vec<(Jid, Element, i64)>,
    /// What asks for the calls that ring, for the next run.
    asked: HashMap<CallId, Asked>,
    ringing: RingingCalls,
    /// The networks the device is in while there are calls.
    network: Leaving,
    /// Calls that did not ring here, of which the user is to be told if
    /// nobody took them.
    unheard: Vec<record::Unheard>,
}

/// A message that asks for a call: from whom, what, and when.
type Asked = (String, String, i64);

impl CallSession {
    pub(crate) fn load(storage: &Storage, account: &AccountId) -> Self {
        let (ringing, before) = RingingCalls::load::<Asked>(storage, account);
        let waiting = before.into_iter().filter_map(|(from, said, sent)| {
            Some((Jid::new(&from).ok()?, said.parse().ok()?, sent))
        });
        Self {
            calls: Default::default(),
            services: HashMap::new(),
            iqs: HashMap::new(),
            waiting: waiting.collect(),
            asked: HashMap::new(),
            ringing,
            network: Leaving::default(),
            unheard: Vec::new(),
        }
    }

    pub(crate) fn are_any(&self) -> bool {
        self.calls.are_any()
    }
}

fn relays(service: &Element) -> bool {
    service.is("service", NS_SERVICES) && matches!(service.attr("type"), Some("turn" | "turns"))
}

/// Whether a service takes only those with a password, and gave none.
fn lacks_password(service: &Element) -> bool {
    relays(service)
        && matches!(service.attr("restricted"), Some("1" | "true"))
        && !(service.attr("username").is_some() && service.attr("password").is_some())
}

/// What tells services of a server apart.
fn address(service: &Element) -> [Option<&str>; 3] {
    ["type", "host", "port"].map(|name| service.attr(name))
}

/// The requests for the passwords that the server gives out for one service
/// at a time (XEP-0215 §3.3).
fn password_requests(services: &Element) -> Vec<Element> {
    let mut asked = Vec::new();
    for service in services.children().filter(|s| lacks_password(s)) {
        let of = address(service);
        // One over UDP and one over TCP have the same.
        if !asked.contains(&of) && asked.len() < MOST_PASSWORDS {
            asked.push(of);
        }
    }
    let request = |[kind, host, port]: [Option<&str>; 3]| {
        let service = Element::builder("service", NS_SERVICES)
            .attr(xml_ncname!("type").into(), kind)
            .attr(xml_ncname!("host").into(), host)
            .attr(xml_ncname!("port").into(), port);
        Element::builder("credentials", NS_SERVICES)
            .append(service)
            .build()
    };
    asked.into_iter().map(request).collect()
}

/// Notes the passwords of a `<credentials/>` with the services they are for.
fn add_passwords(services: &mut Element, answer: &Element) {
    let given = answer.children().filter(|s| relays(s));
    for given in given {
        let [kind, host, port] = address(given);
        for service in services.children_mut().filter(|s| lacks_password(s)) {
            let of = address(service);
            // It need not repeat the port.
            if of[..2] != [kind, host] || (port.is_some() && of[2] != port) {
                continue;
            }
            for name in [xml_ncname!("username"), xml_ncname!("password")] {
                let value = given.attr(name.as_str());
                service.set_attr(Namespace::NONE, name.into(), value);
            }
        }
    }
}

/// The servers of a `<services/>` that calls are of use with.
fn ice_servers(services: &Element) -> Vec<IceServer> {
    let servers = services
        .children()
        .filter(|s| s.is("service", NS_SERVICES) && !lacks_password(s));
    servers
        .filter_map(|service| {
            let kind = service.attr("type")?;
            let relays = match kind {
                "stun" | "stuns" => false,
                "turn" | "turns" => true,
                _ => return None,
            };
            let host = service.attr("host").filter(|h| !h.is_empty())?;
            let host = match host.contains(':') && !host.starts_with('[') {
                true => format!("[{host}]"),
                false => host.to_owned(),
            };
            let mut url = format!("{kind}:{host}");
            if let Some(port) = service.attr("port").and_then(|p| p.parse::<u16>().ok()) {
                url += &format!(":{port}");
            }
            if let Some(over @ ("udp" | "tcp")) = service.attr("transport").filter(|_| relays) {
                url += &format!("?transport={over}");
            }
            let given = |name| {
                let value = service.attr(name).filter(|_| relays);
                value.unwrap_or_default().to_owned()
            };
            Some(IceServer {
                urls: vec![url],
                username: given("username"),
                credential: given("password"),
            })
        })
        .collect()
}

/// How long ago a message was sent, in milliseconds.
fn age(message: &XmppMessage, forwarded: Option<&Delay>) -> i64 {
    let delay = message
        .payloads
        .iter()
        .find_map(|p| Delay::try_from(p.clone()).ok());
    delay
        .as_ref()
        .or(forwarded)
        .map_or(0, |delay| now_ms() - delay.stamp.0.timestamp_millis())
}

fn refusal(why: Refusal) -> StanzaError {
    let (type_, condition, text) = match why {
        Refusal::Unknown => (
            ErrorType::Cancel,
            DefinedCondition::ItemNotFound,
            "There is no such call",
        ),
        Refusal::TieBreak => (
            ErrorType::Cancel,
            DefinedCondition::Conflict,
            "The other side asked first",
        ),
        Refusal::Bad => (
            ErrorType::Modify,
            DefinedCondition::BadRequest,
            "Not a call Vireo understands",
        ),
        Refusal::NotAllowed => (
            ErrorType::Cancel,
            DefinedCondition::ServiceUnavailable,
            "Not supported by this client",
        ),
    };
    let mut error = StanzaError::new(type_, condition, "en", text);
    error.other = why.condition();
    error
}

impl Session {
    pub(crate) async fn call_command(&mut self, command: CallCommand) -> Result<()> {
        let device = self.e2e.omemo.as_ref().map(|omemo| omemo.device_id());
        let calls = &mut self.calls.calls;
        let now = now_ms();
        match command {
            CallCommand::Start {
                call,
                conversation,
                video,
                ..
            } => match self.callee(&conversation) {
                Ok(to) => self.calls.calls.start(call, to, video, now),
                Err(e) => {
                    self.ctx.events.send(CallEvent::Ended {
                        call,
                        reason: CallEnd::Failed(format!("{e:#}")),
                    });
                }
            },
            CallCommand::Accept(call) => calls.accept(&call, device, now),
            CallCommand::Decline(call) => calls.decline(&call),
            CallCommand::Describe { call, description } => calls.describe(&call, description, now),
            CallCommand::Candidates {
                call, candidates, ..
            } => calls.add_candidates(&call, candidates),
            CallCommand::SetSending {
                call,
                sound,
                pictures,
                screen,
            } => calls.set_sending(&call, sound, pictures, screen),
            CallCommand::HangUp { call, failed } => calls.hang_up(&call, failed),
        }
        self.carry_out_calls().await
    }

    /// The person a conversation is with, if they can be called.
    fn callee(&self, conversation: &ConversationId) -> Result<BareJid> {
        let jid = BareJid::new(&conversation.0)?;
        if self.rooms.contains_key(&jid) {
            bail!("Vireo cannot call a group on XMPP.");
        }
        if pm::occupant(&jid).is_some() {
            bail!("Someone in a group can only be called from a conversation with them alone.");
        }
        Ok(jid)
    }

    async fn carry_out_calls(&mut self) -> Result<()> {
        // Carrying one out may bring more.
        loop {
            let todo = self.calls.calls.take();
            if todo.is_empty() {
                let calls = &mut self.calls;
                calls.asked.retain(|id, _| calls.calls.rings(id));
                // Before the roster came, those of the last run still wait.
                if self.answers.roster_ready {
                    let asked: Vec<&Asked> = calls.asked.values().collect();
                    calls.ringing.set(&asked);
                }
                return Ok(());
            }
            for one in todo {
                self.carry_out_call(one).await?;
            }
        }
    }

    async fn carry_out_call(&mut self, one: Do) -> Result<()> {
        match one {
            Do::Tell(event) => {
                self.keep_call_event(&event);
                self.ctx.events.send(event);
            }
            Do::Message { to, payload } => {
                let id = match (payload.name(), payload.attr("id")) {
                    ("propose", Some(call)) => format!("{PROPOSAL}{call}"),
                    _ => self.next_id("call"),
                };
                let mut message = XmppMessage::new_with_type(MessageType::Chat, Some(to));
                message.id = Some(MessageId(id));
                message.payloads = vec![payload, hint("store")];
                self.keep_call(record::sent(message.clone()), None, Some(false));
                self.send(message.into()).await?;
            }
            Do::Ask {
                call,
                to,
                mut payload,
                seal,
            } => {
                if let Some(device) = seal
                    && let Err(e) = self.seal_call(&mut payload, &to.to_bare(), device)
                {
                    log::warn!("xmpp call: cannot protect the fingerprints: {e:#}");
                    self.calls.calls.unsealed(&call);
                    return Ok(());
                }
                let id = self.next_id("jingle");
                let action = jingle::request_name(&payload).to_owned();
                self.calls
                    .iqs
                    .insert(id.clone(), CallIq::Request(call, action));
                self.send(iq_set(id, Some(to), payload).into()).await?;
            }
            Do::Key { call, of, device } => {
                let known = self.e2e.omemo.as_ref();
                let known = known.map(|o| o.has_session_in(Version::Legacy, of.as_str(), device));
                match known {
                    Some(false) => self.fetch_legacy_bundle(&of, device).await?,
                    known => self.calls.calls.key(&call, known.is_some(), now_ms()),
                }
            }
            Do::Features { call, of } => {
                let id = self.next_id("features");
                self.calls.iqs.insert(id.clone(), CallIq::Features(call));
                let query = Element::builder("query", NS_DISCO_INFO).build();
                self.send(iq_get(id, Some(of), query).into()).await?;
            }
            Do::Servers(call) => {
                let waits = Services {
                    asked: now_ms(),
                    known: None,
                    waits: 0,
                };
                self.calls.services.insert(call.clone(), waits);
                let services = Element::builder("services", NS_SERVICES).build();
                self.ask_services(services, CallIq::Servers(call)).await?;
            }
        }
        Ok(())
    }

    async fn ask_services(&mut self, request: Element, kind: CallIq) -> Result<()> {
        let id = self.next_id("services");
        self.calls.iqs.insert(id.clone(), kind);
        let server = Jid::from(BareJid::from_parts(None, self.own.domain()));
        self.send(iq_get(id, Some(server), request).into()).await
    }

    /// Has a call connect, with what the server said until now.
    fn connect_call(&mut self, call: &CallId) {
        if let Some(services) = self.calls.services.remove(call) {
            let servers = services.known.as_ref().map(ice_servers);
            self.calls.calls.servers(call, servers.unwrap_or_default());
        }
    }

    fn seal_call(&mut self, request: &mut Element, to: &BareJid, device: u32) -> Result<()> {
        let omemo = self.e2e.omemo.as_mut().context("OMEMO is unavailable")?;
        seal::seal(request, omemo, to, device)
    }

    /// The key of someone's device came, or does not.
    pub(crate) async fn call_key_came(
        &mut self,
        of: &BareJid,
        device: u32,
        usable: bool,
    ) -> Result<()> {
        for call in self.calls.calls.wait_for_key(of, device) {
            self.calls.calls.key(&call, usable, now_ms());
        }
        self.carry_out_calls().await
    }

    /// Handles a message about a call. Returns whether it was one.
    pub(crate) async fn on_call_message(&mut self, unwrapped: &Unwrapped) -> Result<bool> {
        let message = &unwrapped.message;
        let said = message
            .payloads
            .iter()
            .find(|p| p.ns() == jingle::NS_MESSAGE);
        let Some(said) = said else {
            return Ok(false);
        };
        let of_use = matches!(message.type_, MessageType::Chat | MessageType::Normal);
        let from = match (&message.from, &unwrapped.envelope) {
            (Some(from), _) => from.clone(),
            (None, Envelope::CarbonSent) => self.own.clone().into(),
            (None, _) => return Ok(true),
        };
        if of_use {
            let sent = now_ms() - age(message, unwrapped.forwarded_delay.as_ref());
            if self.answers.roster_ready {
                self.hear_call(&from, said, sent);
                self.carry_out_calls().await?;
            } else if self.calls.waiting.len() < 100 {
                self.calls.waiting.push((from, said.clone(), sent));
            }
        }
        Ok(true)
    }

    fn hear_call(&mut self, from: &Jid, said: &Element, sent: i64) {
        let person = from.to_bare();
        let now = now_ms();
        let name = self.contact_name(&person);
        let who = Caller {
            from,
            name: &name,
            known: self.subscriptions.contains_key(&person),
            near: self.shares_presence(&person),
        };
        let mine = person == self.own;
        self.calls.calls.heard(who, mine, said, now - sent, now);
        let id = CallId(said.attr("id").unwrap_or_default().to_owned());
        if said.name() == "propose" && self.calls.calls.rings(&id) {
            let asked = (from.to_string(), String::from(said), sent);
            self.calls.asked.insert(id, asked);
        }
    }

    /// The roster came, or will not.
    pub(crate) async fn hear_waiting_calls(&mut self) -> Result<()> {
        for (from, said, sent) in std::mem::take(&mut self.calls.waiting) {
            self.hear_call(&from, &said, sent);
        }
        self.carry_out_calls().await
    }

    /// A message was refused. Returns whether it asked for a call.
    pub(crate) async fn on_call_message_error(&mut self, message: &XmppMessage) -> Result<bool> {
        let id = message
            .id
            .as_ref()
            .and_then(|id| id.0.strip_prefix(PROPOSAL));
        let Some(call) = id.map(|id| CallId(id.to_owned())) else {
            return Ok(false);
        };
        let error = message
            .payloads
            .iter()
            .find_map(|p| StanzaError::try_from(p.clone()).ok());
        let why = error.map_or_else(|| "They cannot be reached.".into(), |e| reason(&e));
        if let Some(from) = &message.from {
            self.calls.calls.unreachable(&call, from, why);
        }
        self.carry_out_calls().await?;
        Ok(true)
    }

    /// Answers a request about a session.
    pub(crate) async fn on_jingle(
        &mut self,
        from: Jid,
        id: String,
        mut asked: Element,
    ) -> Result<()> {
        let person = from.to_bare();
        // Strangers use up none of this side's keys.
        let (seal, republish) = match self.subscriptions.contains_key(&person) {
            true => seal::open(&mut asked, self.e2e.omemo.as_mut(), &person),
            false => (Seal::Open, false),
        };
        if republish {
            self.publish_bundles().await?;
        }
        let name = self.contact_name(&person);
        let who = Caller {
            from: &from,
            name: &name,
            known: self.subscriptions.contains_key(&person),
            near: self.shares_presence(&person),
        };
        let answer: Stanza = match self.calls.calls.asked(who, &asked, seal, now_ms()) {
            Ok(()) => result_to(Some(from), id),
            Err(why) => {
                let action = asked.attr("action").unwrap_or_default();
                log::info!("xmpp call: refused {action}: {why:?}");
                Iq::from_error(id, refusal(why)).with_to(from).into()
            }
        };
        self.send(answer).await?;
        self.carry_out_calls().await
    }

    pub(crate) async fn on_call_iq(
        &mut self,
        kind: CallIq,
        result: Result<Option<Element>, StanzaError>,
    ) -> Result<()> {
        match (kind, result) {
            (CallIq::Servers(call), result) => {
                let known = result.unwrap_or_else(|e| {
                    log::info!("the server helps with no calls: {}", reason(&e));
                    None
                });
                // Otherwise it took too long.
                if let Some(services) = self.calls.services.get_mut(&call) {
                    let requests = known.as_ref().map(password_requests).unwrap_or_default();
                    services.known = known;
                    services.waits = requests.len();
                    if requests.is_empty() {
                        self.connect_call(&call);
                    }
                    for request in requests {
                        let kind = CallIq::Credentials(call.clone());
                        self.ask_services(request, kind).await?;
                    }
                }
            }
            (CallIq::Credentials(call), result) => {
                if let Some(services) = self.calls.services.get_mut(&call) {
                    services.waits = services.waits.saturating_sub(1);
                    match (&mut services.known, result) {
                        (Some(known), Ok(Some(answer))) => add_passwords(known, &answer),
                        (_, Err(e)) => {
                            log::info!("the server gives no password: {}", reason(&e));
                        }
                        _ => {}
                    }
                    if services.waits == 0 {
                        self.connect_call(&call);
                    }
                }
            }
            (CallIq::Features(call), result) => {
                let takes = |info: Element| {
                    info.children().any(|c| {
                        c.is("feature", NS_DISCO_INFO) && c.attr("var") == Some(sdp::NS_CATEGORY)
                    })
                };
                if result.ok().flatten().is_some_and(takes) {
                    self.calls.calls.takes_screen(&call);
                }
            }
            (CallIq::Request(call, action), Ok(_)) => self.calls.calls.taken(&call, &action),
            (CallIq::Request(call, action), Err(e)) => {
                self.calls.calls.refused(&call, &action, reason(&e));
            }
        }
        self.carry_out_calls().await
    }

    /// Connects anew once the device left a network: a call that goes on in
    /// another one cannot wait for the old connection to show that it is
    /// dead.
    pub(crate) fn follow_network(&mut self) {
        if self.calls.network.has_left() {
            log::info!("xmpp: the device left a network during a call; connecting again");
            self.client.reconnect();
        }
    }

    /// Ends what took too long.
    pub(crate) async fn calls_on_time(&mut self) -> Result<()> {
        if !self.calls.are_any() {
            self.calls.network = Leaving::default();
        }
        let now = now_ms();
        let services = self.calls.services.iter();
        let late = services.filter(|(_, services)| services.asked + SERVERS < now);
        let late: Vec<CallId> = late.map(|(call, _)| call.clone()).collect();
        for call in late {
            self.connect_call(&call);
        }
        self.calls.calls.on_time(now);
        self.carry_out_calls().await?;
        self.tell_unheard_calls().await
    }

    /// Ends the calls there are, for the other sides too.
    pub(crate) async fn finish_calls(&mut self) {
        let calls = &mut self.calls.calls;
        for call in calls.ids() {
            calls.leave(&call);
        }
        if let Err(e) = self.carry_out_calls().await {
            log::warn!("a call may not have ended for the other side: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers_become_addresses() {
        let services: Element = "<services xmlns='urn:xmpp:extdisco:2'>\
             <service type='stun' host='192.0.2.1' port='3478' transport='udp'/>\
             <service type='turn' host='2001:db8::1' port='3478' transport='tcp' \
              username='u' password='p' restricted='1'/>\
             <service type='turns' host='turn.example' username='u' password='p'/>\
             <service type='ftp' host='files.example'/>\
             </services>"
            .parse()
            .unwrap();
        let servers = ice_servers(&services);
        let urls: Vec<&str> = servers.iter().map(|s| s.urls[0].as_str()).collect();
        assert_eq!(
            urls,
            [
                "stun:192.0.2.1:3478",
                "turn:[2001:db8::1]:3478?transport=tcp",
                "turns:turn.example",
            ]
        );
        assert_eq!(servers[0].username, "");
        assert_eq!(servers[1].credential, "p");
    }
    #[test]
    fn passwords_come_for_one_service_at_a_time() {
        let mut services: Element = "<services xmlns='urn:xmpp:extdisco:2'>\
             <service type='stun' host='s.example' port='3478' restricted='1'/>\
             <service type='turn' host='t.example' port='3478' transport='udp' restricted='1'/>\
             <service type='turn' host='t.example' port='3478' transport='tcp' \
              restricted='true'/>\
             <service type='turns' host='t.example' port='5349' restricted='1'/>\
             <service type='turn' host='given.example' username='u' password='p' \
              restricted='1'/>\
             <service type='turn' host='anyone.example'/>\
             </services>"
            .parse()
            .unwrap();
        let requests = password_requests(&services);
        let asked: Vec<_> = requests
            .iter()
            .map(|r| address(r.children().next().unwrap()))
            .collect();
        assert_eq!(
            asked,
            [
                [Some("turn"), Some("t.example"), Some("3478")],
                [Some("turns"), Some("t.example"), Some("5349")],
            ]
        );
        let users = |services: &Element| -> Vec<(String, String)> {
            let servers = ice_servers(services).into_iter();
            servers.map(|s| (s.urls[0].clone(), s.username)).collect()
        };
        let known = [
            ("stun:s.example:3478".to_owned(), String::new()),
            ("turn:given.example".to_owned(), "u".to_owned()),
            ("turn:anyone.example".to_owned(), String::new()),
        ];
        assert_eq!(users(&services), known, "without one it is of no use");

        // Without the port, as the specification lets it.
        let answer: Element = "<credentials xmlns='urn:xmpp:extdisco:2'>\
             <service type='turn' host='t.example' username='new' password='secret'/>\
             </credentials>"
            .parse()
            .unwrap();
        add_passwords(&mut services, &answer);
        let users = users(&services);
        assert_eq!(users.len(), 5);
        assert_eq!(
            users[1],
            ("turn:t.example:3478?transport=udp".into(), "new".into())
        );
        assert_eq!(
            users[2],
            ("turn:t.example:3478?transport=tcp".into(), "new".into())
        );
        assert_eq!(users[3].1, "u", "one that has a password keeps it");
    }
}
