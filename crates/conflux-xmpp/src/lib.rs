//! XMPP backend for Conflux, built on tokio-xmpp and xmpp-parsers.
//!
//! One account is one [`run`] task holding one client connection. The
//! client handles STARTTLS, SASL, resource binding, reconnection and Stream
//! Management (XEP-0198); this module implements the IM layer: roster,
//! one-to-one chat, Message Carbons, MAM history and MUC.

mod connector;
mod parse;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use conflux_core::{
    BackendCommand, BackendContext, BackendEvent, Conversation, ConversationId, ConversationKind,
    Message, MessageState, Protocol, StartMode, StoredAccount, now_ms, secret_keys,
};
use futures_util::StreamExt as _;
use tokio::sync::mpsc;
use tokio_xmpp::connect::DnsConfig;
use tokio_xmpp::jid::{BareJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::parsers::carbons;
use tokio_xmpp::parsers::data_forms::{DataForm, DataFormType, Field};
use tokio_xmpp::parsers::disco::{DiscoInfoQuery, DiscoInfoResult, Identity};
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::mam;
use tokio_xmpp::parsers::message::{Id as MessageId, Lang, Message as XmppMessage};
use tokio_xmpp::parsers::muc::muc::{History, Muc};
use tokio_xmpp::parsers::muc::user::{MucUser, Status as MucStatus};
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::presence::{Presence, Type as PresenceType};
use tokio_xmpp::parsers::roster::{Roster, Subscription};
use tokio_xmpp::parsers::rsm::SetQuery;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, ErrorType, StanzaError};
use tokio_xmpp::parsers::stanza_id::OriginId;
use tokio_xmpp::{Client, Event, Stanza};

use crate::connector::{Attempt, ReportingConnector};
use crate::parse::{Envelope, ParseContext};

/// Messages requested per MAM page.
const MAM_PAGE: usize = 30;
/// How long a send may wait for the transport before it counts as failed.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs one XMPP account until it logs out, shuts down or the UI goes away.
pub async fn run(ctx: BackendContext) {
    let events = ctx.events.clone();
    match Session::start(ctx) {
        Ok(session) => session.run().await,
        Err(e) => {
            events.send(BackendEvent::LoginFailed(format!("{e:#}")));
        }
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct SavedRoom {
    jid: String,
    nick: String,
}

struct Room {
    nick: String,
    joined: bool,
}

/// Paging state of one conversation's archive.
#[derive(Default)]
struct History_ {
    /// Archive id of the oldest message fetched so far.
    oldest: Option<String>,
    complete: bool,
    in_flight: bool,
}

struct MamQuery {
    conversation: BareJid,
    /// The archive the results must come from.
    archive: BareJid,
}

struct Session {
    ctx: BackendContext,
    client: Client,
    own: BareJid,
    server: String,
    password: String,
    ever_online: bool,
    /// Connection attempts reported by [`ReportingConnector`].
    attempts: mpsc::UnboundedReceiver<Attempt>,
    /// Attempts started since the stream was last online.
    attempts_since_online: u32,
    /// Whether the latest attempt already reported its own failure.
    last_attempt_failed: bool,
    roster: BTreeMap<BareJid, Conversation>,
    rooms: HashMap<BareJid, Room>,
    open: HashSet<BareJid>,
    history: HashMap<BareJid, History_>,
    /// MAM queries in flight, by query id.
    mam_queries: HashMap<String, MamQuery>,
    /// Query id by IQ id, to match the final `<fin/>` result.
    mam_iqs: HashMap<String, String>,
    /// Sent messages not yet confirmed, for error reporting.
    pending: HashMap<String, (BareJid, Message)>,
    counter: u64,
}

impl Session {
    fn start(ctx: BackendContext) -> Result<Self> {
        let (user, server, password) = match &ctx.mode {
            StartMode::Login(request) => (
                request.user.trim().to_owned(),
                request.server.trim().to_owned(),
                request.password.clone(),
            ),
            StartMode::Restore => {
                let account = ctx
                    .storage
                    .load_accounts()
                    .into_iter()
                    .find(|a| a.id == ctx.account)
                    .ok_or_else(|| anyhow!("account not found"))?;
                let password = ctx
                    .storage
                    .secret(&ctx.account, secret_keys::XMPP_PASSWORD)
                    .ok_or_else(|| anyhow!("no stored password; sign in again"))?;
                (account.user_id, account.server, password)
            }
        };
        let own = BareJid::new(&user).context("enter a JID like you@example.org")?;
        if own.node().is_none() {
            anyhow::bail!("enter a JID like you@example.org");
        }
        let (client, attempts) = connect(&own, &server, &password);
        ctx.events.send(BackendEvent::Status("Connecting…".into()));
        Ok(Self {
            ctx,
            client,
            own,
            server,
            password,
            ever_online: false,
            attempts,
            attempts_since_online: 0,
            last_attempt_failed: false,
            roster: BTreeMap::new(),
            rooms: HashMap::new(),
            open: HashSet::new(),
            history: HashMap::new(),
            mam_queries: HashMap::new(),
            mam_iqs: HashMap::new(),
            pending: HashMap::new(),
            counter: 0,
        })
    }

    async fn run(mut self) {
        for room in self.load_rooms() {
            if let Ok(jid) = BareJid::new(&room.jid) {
                self.rooms.insert(
                    jid,
                    Room {
                        nick: room.nick,
                        joined: false,
                    },
                );
            }
        }
        loop {
            tokio::select! {
                event = self.client.next() => {
                    let Some(event) = event else { break };
                    match self.handle_event(event).await {
                        Ok(true) => {}
                        Ok(false) => return,
                        Err(e) => log::warn!("xmpp: {e:#}"),
                    }
                }
                Some(attempt) = self.attempts.recv() => {
                    if !self.on_attempt(attempt) {
                        return;
                    }
                }
                command = self.ctx.commands.recv() => {
                    let Ok(command) = command else { break };
                    match command {
                        BackendCommand::Logout => {
                            self.logout().await;
                            return;
                        }
                        BackendCommand::Shutdown => break,
                        other => {
                            if let Err(e) = self.handle_command(other).await {
                                self.ctx.events.error(format!("{e:#}"));
                            }
                        }
                    }
                }
            }
        }
        let _ = self.client.send_end().await;
    }

    /// Turns connection attempts into sign-in failures or status text, since
    /// tokio-xmpp retries every failure silently. Returns `false` when the
    /// session must end.
    fn on_attempt(&mut self, attempt: Attempt) -> bool {
        let failure = match attempt {
            Attempt::Started => {
                self.attempts_since_online += 1;
                let previous_failed = std::mem::take(&mut self.last_attempt_failed);
                if self.attempts_since_online < 2 || previous_failed {
                    return true;
                }
                // The previous attempt connected but never went online: the
                // server refused authentication or resource binding.
                "the server did not accept the sign-in; check the JID and password".to_owned()
            }
            Attempt::Failed(reason) => {
                self.last_attempt_failed = true;
                reason
            }
        };
        if !self.ever_online && matches!(self.ctx.mode, StartMode::Login(_)) {
            self.ctx.events.send(BackendEvent::LoginFailed(failure));
            return false;
        }
        self.ctx
            .events
            .send(BackendEvent::Status(format!("Retrying: {failure}")));
        true
    }

    /// Returns `false` when the session must end.
    async fn handle_event(&mut self, event: Event) -> Result<bool> {
        match event {
            Event::Online { resumed, .. } => {
                self.attempts_since_online = 0;
                self.last_attempt_failed = false;
                if !self.ever_online {
                    self.ever_online = true;
                    self.on_first_login()?;
                }
                self.ctx.events.send(BackendEvent::Status(String::new()));
                if !resumed {
                    self.on_new_stream().await?;
                }
            }
            Event::Disconnected(error) => {
                let auth = matches!(error, tokio_xmpp::Error::Auth(_));
                if !self.ever_online && (auth || matches!(self.ctx.mode, StartMode::Login(_))) {
                    let reason = if auth {
                        "wrong JID or password".to_owned()
                    } else {
                        error.to_string()
                    };
                    self.ctx.events.send(BackendEvent::LoginFailed(reason));
                    return Ok(false);
                }
                for room in self.rooms.values_mut() {
                    room.joined = false;
                }
                self.ctx
                    .events
                    .send(BackendEvent::Disconnected(error.to_string()));
            }
            Event::Stanza(Stanza::Message(message)) => self.on_message(message),
            Event::Stanza(Stanza::Iq(iq)) => self.on_iq(iq).await?,
            Event::Stanza(Stanza::Presence(presence)) => self.on_presence(presence),
        }
        Ok(true)
    }

    fn on_first_login(&mut self) -> Result<()> {
        if let StartMode::Login(_) = self.ctx.mode {
            self.ctx.storage.set_secret(
                &self.ctx.account,
                secret_keys::XMPP_PASSWORD,
                &self.password,
            )?;
            self.ctx.storage.save_account(StoredAccount {
                id: self.ctx.account.clone(),
                protocol: Protocol::Xmpp,
                user_id: self.own.to_string(),
                server: self.server.clone(),
            })?;
        }
        self.ctx.events.send(BackendEvent::LoggedIn {
            user_id: self.own.to_string(),
        });
        Ok(())
    }

    /// Session setup after a fresh (not resumed) stream: presence, roster,
    /// carbons, and rejoining rooms.
    async fn on_new_stream(&mut self) -> Result<()> {
        self.send(Presence::available().into()).await?;
        self.send(
            Iq::from_get(
                "roster",
                Roster {
                    ver: None,
                    items: vec![],
                },
            )
            .into(),
        )
        .await?;
        self.send(Iq::from_set("carbons", carbons::Enable).into())
            .await?;
        let rooms: Vec<(BareJid, String)> = self
            .rooms
            .iter()
            .map(|(jid, room)| (jid.clone(), room.nick.clone()))
            .collect();
        for (jid, nick) in rooms {
            self.join_presence(&jid, &nick).await?;
        }
        Ok(())
    }

    fn on_message(&mut self, message: XmppMessage) {
        if message.type_ == tokio_xmpp::parsers::message::MessageType::Error {
            self.on_message_error(&message);
            return;
        }
        let unwrapped = parse::unwrap(message, &self.own);
        let mut archive_query = None;
        if let Envelope::Archive {
            query_id, archive, ..
        } = &unwrapped.envelope
        {
            // Only accept results for queries we made, from the archive we asked.
            let Some(query) = query_id.as_ref().and_then(|q| self.mam_queries.get(q)) else {
                return;
            };
            if &query.archive != archive {
                return;
            }
            archive_query = Some(query.conversation.clone());
        }
        let live = unwrapped.envelope != Envelope::CarbonSent && archive_query.is_none();
        let rooms = &self.rooms;
        let roster = &self.roster;
        let room_nick = |jid: &BareJid| rooms.get(jid).map(|r| r.nick.clone());
        let contact_name = |jid: &BareJid| roster.get(jid).map(|c| c.name.clone());
        let cx = ParseContext {
            own: &self.own,
            room_nick: &room_nick,
            contact_name: &contact_name,
        };
        let Some(parsed) = parse::parse(unwrapped, &cx) else {
            return;
        };
        if let Some(expected) = &archive_query
            && *expected != parsed.conversation
        {
            return;
        }
        self.pending.remove(&parsed.message.id);
        let id = ConversationId(parsed.conversation.to_string());
        if archive_query.is_none() {
            self.touch_conversation(&parsed.conversation, parsed.group, &parsed.message, live);
        }
        self.ctx.events.send(BackendEvent::MessagesUpserted {
            conversation: id,
            messages: vec![parsed.message],
        });
    }

    fn on_message_error(&mut self, message: &XmppMessage) {
        let Some(id) = message.id.as_ref().map(|i| i.0.clone()) else {
            return;
        };
        if let Some((conversation, mut failed)) = self.pending.remove(&id) {
            failed.state = MessageState::Failed;
            self.ctx.events.send(BackendEvent::MessagesUpserted {
                conversation: ConversationId(conversation.to_string()),
                messages: vec![failed],
            });
        }
    }

    /// Updates the conversation preview, creating it for unknown senders.
    fn touch_conversation(&mut self, jid: &BareJid, group: bool, message: &Message, live: bool) {
        let open = self.open.contains(jid);
        let conversation = if group {
            let mut c = room_conversation(jid);
            c.last_message = Some(format!("{}: {}", message.sender_name, message.body));
            c
        } else {
            let entry = self.roster.entry(jid.clone()).or_insert_with(|| {
                Conversation::new(jid.as_str(), jid.as_str(), ConversationKind::Direct)
            });
            entry.last_message = Some(message.body.clone());
            if live && !message.own && !open {
                entry.unread += 1;
            }
            entry.last_activity_ms = Some(message.timestamp_ms);
            entry.clone()
        };
        let mut conversation = conversation;
        conversation.last_activity_ms = Some(message.timestamp_ms);
        self.ctx
            .events
            .send(BackendEvent::ConversationUpserted(conversation));
    }

    async fn on_iq(&mut self, iq: Iq) -> Result<()> {
        match iq {
            Iq::Result {
                id, payload, from, ..
            } => {
                if id == "roster" {
                    if let Some(payload) = payload {
                        self.set_roster(Roster::try_from(payload)?, true);
                    }
                } else if let Some(query_id) = self.mam_iqs.remove(&id) {
                    self.on_mam_fin(&query_id, payload, from);
                }
            }
            Iq::Error { id, error, .. } => {
                if let Some(query_id) = self.mam_iqs.remove(&id) {
                    // No archive (or no access): treat as the start of history.
                    if let Some(query) = self.mam_queries.remove(&query_id) {
                        log::info!("MAM query for {} failed: {error:?}", query.conversation);
                        let history = self.history.entry(query.conversation.clone()).or_default();
                        history.complete = true;
                        history.in_flight = false;
                        self.ctx
                            .events
                            .send(BackendEvent::HistoryExhausted(ConversationId(
                                query.conversation.to_string(),
                            )));
                    }
                } else if id == "carbons" {
                    log::info!("server refused carbons: {error:?}");
                }
            }
            Iq::Set {
                from, id, payload, ..
            } => {
                let from_server = from.as_ref().is_none_or(|f| f.to_bare() == self.own);
                if from_server && payload.is("query", ns::ROSTER) {
                    // Roster push (RFC 6121 §2.1.6).
                    self.set_roster(Roster::try_from(payload)?, false);
                    self.send(result_to(from, id)).await?;
                } else {
                    self.send(error_reply(from, id)).await?;
                }
            }
            Iq::Get {
                from, id, payload, ..
            } => {
                if payload.is("query", ns::DISCO_INFO) {
                    let query = DiscoInfoQuery::try_from(payload)?;
                    let mut reply = Iq::from_result(id, Some(disco_info(query.node)));
                    if let Some(to) = from {
                        reply = reply.with_to(to);
                    }
                    self.send(reply.into()).await?;
                } else if payload.is("ping", ns::PING) {
                    self.send(result_to(from, id)).await?;
                } else {
                    self.send(error_reply(from, id)).await?;
                }
            }
        }
        Ok(())
    }

    fn set_roster(&mut self, roster: Roster, full: bool) {
        for item in roster.items {
            if item.subscription == Subscription::Remove {
                self.roster.remove(&item.jid);
                self.ctx
                    .events
                    .send(BackendEvent::ConversationRemoved(ConversationId(
                        item.jid.to_string(),
                    )));
                continue;
            }
            let name = item.name.clone().unwrap_or_else(|| item.jid.to_string());
            let entry = self.roster.entry(item.jid.clone()).or_insert_with(|| {
                Conversation::new(item.jid.as_str(), name.clone(), ConversationKind::Direct)
            });
            entry.name = name;
            if !full {
                self.ctx
                    .events
                    .send(BackendEvent::ConversationUpserted(entry.clone()));
            }
        }
        if full {
            self.publish_conversations();
        }
    }

    fn publish_conversations(&self) {
        let mut list: Vec<Conversation> = self.roster.values().cloned().collect();
        list.extend(self.rooms.keys().map(room_conversation));
        self.ctx.events.send(BackendEvent::ConversationsReset(list));
    }

    fn on_presence(&mut self, presence: Presence) {
        let Some(from) = presence.from.clone() else {
            return;
        };
        let bare = from.to_bare();
        let Some(room) = self.rooms.get_mut(&bare) else {
            return;
        };
        let is_self = presence
            .payloads
            .iter()
            .filter(|p| p.is("x", ns::MUC_USER))
            .filter_map(|p| MucUser::try_from(p.clone()).ok())
            .any(|u| u.status.contains(&MucStatus::SelfPresence))
            || from.resource().map(|r| r.as_str()) == Some(room.nick.as_str());
        match presence.type_ {
            PresenceType::Error => {
                if !room.joined {
                    self.rooms.remove(&bare);
                    self.save_rooms();
                    self.ctx
                        .events
                        .send(BackendEvent::ConversationRemoved(ConversationId(
                            bare.to_string(),
                        )));
                    self.ctx.events.error(format!("Could not join {bare}"));
                }
            }
            PresenceType::None if is_self && !room.joined => {
                room.joined = true;
                self.save_rooms();
                self.ctx
                    .events
                    .send(BackendEvent::ConversationUpserted(room_conversation(&bare)));
            }
            PresenceType::Unavailable if is_self => room.joined = false,
            _ => {}
        }
    }

    async fn handle_command(&mut self, command: BackendCommand) -> Result<()> {
        match command {
            BackendCommand::OpenConversation(id) => {
                let jid = BareJid::new(&id.0)?;
                self.open.insert(jid.clone());
                if let Some(c) = self.roster.get_mut(&jid) {
                    c.unread = 0;
                }
                let history = self.history.entry(jid.clone()).or_default();
                if history.oldest.is_none() && !history.complete && !history.in_flight {
                    self.query_archive(jid).await?;
                }
            }
            BackendCommand::CloseConversation(id) => {
                if let Ok(jid) = BareJid::new(&id.0) {
                    self.open.remove(&jid);
                }
            }
            BackendCommand::LoadOlder(id) => {
                let jid = BareJid::new(&id.0)?;
                let history = self.history.entry(jid.clone()).or_default();
                if history.complete {
                    self.ctx.events.send(BackendEvent::HistoryExhausted(id));
                } else if !history.in_flight {
                    self.query_archive(jid).await?;
                }
            }
            BackendCommand::SendText { conversation, body } => {
                self.send_text(BareJid::new(&conversation.0)?, body).await?;
            }
            BackendCommand::MarkRead(id) => {
                if let Ok(jid) = BareJid::new(&id.0)
                    && let Some(c) = self.roster.get_mut(&jid)
                {
                    c.unread = 0;
                    self.ctx
                        .events
                        .send(BackendEvent::ConversationUpserted(c.clone()));
                }
            }
            BackendCommand::Join(target) => {
                let room = BareJid::new(target.trim())
                    .map_err(|_| anyhow!("not a room address: {target}"))?;
                let nick = self.own.node().map(|n| n.to_string()).unwrap_or_default();
                self.rooms.insert(
                    room.clone(),
                    Room {
                        nick: nick.clone(),
                        joined: false,
                    },
                );
                self.join_presence(&room, &nick).await?;
            }
            // Matrix device verification and recovery; OMEMO is not supported yet.
            BackendCommand::Recover(_)
            | BackendCommand::EnableRecovery
            | BackendCommand::StartVerification
            | BackendCommand::AcceptVerification
            | BackendCommand::ConfirmVerification(_)
            | BackendCommand::CancelVerification => {}
            BackendCommand::Logout | BackendCommand::Shutdown => unreachable!(),
        }
        Ok(())
    }

    async fn send_text(&mut self, to: BareJid, body: String) -> Result<()> {
        let group = self.rooms.contains_key(&to);
        let id = self.next_id("msg");
        let mut stanza = if group {
            XmppMessage::groupchat(Some(Jid::from(to.clone())))
        } else {
            XmppMessage::chat(Some(Jid::from(to.clone())))
        };
        stanza.id = Some(MessageId(id.clone()));
        stanza.bodies.insert(Lang(String::new()), body.clone());
        stanza.payloads.push(OriginId { id: id.clone() }.into());

        let mut echo = Message::text(id.clone(), self.own.as_str(), body, now_ms());
        echo.own = true;
        echo.state = MessageState::Sending;
        if group {
            echo.sender_name = self.rooms[&to].nick.clone();
        }
        let conversation = ConversationId(to.to_string());
        self.ctx.events.send(BackendEvent::MessagesUpserted {
            conversation: conversation.clone(),
            messages: vec![echo.clone()],
        });
        if !group {
            self.touch_conversation(&to, false, &echo, false);
        }

        let sent = tokio::time::timeout(SEND_TIMEOUT, self.client.send_stanza(stanza.into())).await;
        match sent {
            Ok(Ok(_)) => {
                // Group messages stay "sending" until the room reflects them.
                if !group {
                    echo.state = MessageState::Sent;
                }
                self.pending.insert(id, (to, echo.clone()));
            }
            Ok(Err(_)) | Err(_) => echo.state = MessageState::Failed,
        }
        self.ctx.events.send(BackendEvent::MessagesUpserted {
            conversation,
            messages: vec![echo],
        });
        Ok(())
    }

    /// Requests the page of archived messages before the oldest one seen.
    async fn query_archive(&mut self, conversation: BareJid) -> Result<()> {
        let group = self.rooms.contains_key(&conversation);
        let history = self.history.entry(conversation.clone()).or_default();
        history.in_flight = true;
        let before = history.oldest.clone().unwrap_or_default();

        let query_id = self.next_id("q");
        let iq_id = self.next_id("mam");
        let fields = if group {
            vec![]
        } else {
            vec![Field::text_single("with", conversation.as_str())]
        };
        let query = mam::Query {
            queryid: Some(mam::QueryId(query_id.clone())),
            node: None,
            form: Some(DataForm::new(DataFormType::Submit, ns::MAM, fields)),
            set: Some(SetQuery {
                max: Some(MAM_PAGE),
                after: None,
                before: Some(before),
                index: None,
            }),
            flip_page: false,
        };
        let archive = if group {
            conversation.clone()
        } else {
            self.own.clone()
        };
        let mut iq = Iq::from_set(iq_id.clone(), query);
        if group {
            iq = iq.with_to(Jid::from(conversation.clone()));
        }
        self.mam_queries.insert(
            query_id.clone(),
            MamQuery {
                conversation,
                archive,
            },
        );
        self.mam_iqs.insert(iq_id, query_id);
        self.send(iq.into()).await
    }

    fn on_mam_fin(&mut self, query_id: &str, payload: Option<Element>, from: Option<Jid>) {
        let Some(query) = self.mam_queries.remove(query_id) else {
            return;
        };
        let from_archive = from
            .map(|f| f.to_bare())
            .unwrap_or_else(|| self.own.clone());
        if from_archive != query.archive {
            return;
        }
        let fin = payload.and_then(|p| mam::Fin::try_from(p).ok());
        let history = self.history.entry(query.conversation.clone()).or_default();
        history.in_flight = false;
        match fin {
            Some(fin) => {
                if let Some(first) = fin.set.first {
                    history.oldest = Some(first.item);
                }
                if fin.complete || fin.set.count == Some(0) || history.oldest.is_none() {
                    history.complete = true;
                }
            }
            None => history.complete = true,
        }
        if history.complete {
            self.ctx
                .events
                .send(BackendEvent::HistoryExhausted(ConversationId(
                    query.conversation.to_string(),
                )));
        }
    }

    async fn join_presence(&mut self, room: &BareJid, nick: &str) -> Result<()> {
        let occupant = room.with_resource_str(nick)?;
        let presence = Presence::available()
            .with_to(occupant)
            .with_payload(Muc::new().with_history(History::new().with_maxstanzas(0)));
        self.send(presence.into()).await
    }

    async fn logout(self) {
        let _ = self.client.send_end().await;
        if let Err(e) = self.ctx.storage.remove_account(&self.ctx.account) {
            log::error!("removing account data: {e:#}");
        }
        self.ctx.events.send(BackendEvent::LoggedOut);
    }

    async fn send(&mut self, stanza: Stanza) -> Result<()> {
        tokio::time::timeout(SEND_TIMEOUT, self.client.send_stanza(stanza))
            .await
            .map_err(|_| anyhow!("timed out sending to server"))??;
        Ok(())
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("conflux-{prefix}-{:x}-{}", now_ms(), self.counter)
    }

    fn rooms_path(&self) -> Option<std::path::PathBuf> {
        self.ctx
            .storage
            .account_dir(&self.ctx.account)
            .ok()
            .map(|d| d.join("xmpp-rooms.json"))
    }

    fn load_rooms(&self) -> Vec<SavedRoom> {
        self.rooms_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_rooms(&self) {
        let rooms: Vec<SavedRoom> = self
            .rooms
            .iter()
            .map(|(jid, room)| SavedRoom {
                jid: jid.to_string(),
                nick: room.nick.clone(),
            })
            .collect();
        if let Some(path) = self.rooms_path()
            && let Err(e) = serde_json::to_vec(&rooms)
                .map_err(anyhow::Error::from)
                .and_then(|b| std::fs::write(path, b).map_err(Into::into))
        {
            log::error!("saving rooms: {e:#}");
        }
    }
}

fn connect(
    own: &BareJid,
    server: &str,
    password: &str,
) -> (Client, mpsc::UnboundedReceiver<Attempt>) {
    let dns = if server.is_empty() {
        DnsConfig::srv_default_client(own.domain().as_str())
    } else {
        let (host, port) = match server.rsplit_once(':') {
            Some((host, port)) => match port.parse::<u16>() {
                Ok(port) => (host, port),
                Err(_) => (server, 5222),
            },
            None => (server, 5222),
        };
        DnsConfig::no_srv(host, port)
    };
    let (connector, attempts) = ReportingConnector::new(dns);
    let client = Client::new_with_connector(
        own.clone(),
        password.to_owned(),
        connector,
        Default::default(),
    );
    (client, attempts)
}

fn room_conversation(jid: &BareJid) -> Conversation {
    let name = jid
        .node()
        .map(|n| n.to_string())
        .unwrap_or_else(|| jid.to_string());
    Conversation::new(jid.as_str(), name, ConversationKind::Group)
}

fn result_to(to: Option<Jid>, id: String) -> Stanza {
    let mut iq = Iq::from_result(id, None::<DiscoInfoResult>);
    if let Some(to) = to {
        iq = iq.with_to(to);
    }
    iq.into()
}

/// RFC 6120 §8.2.3: unsupported IQ requests get `service-unavailable`.
fn error_reply(to: Option<Jid>, id: String) -> Stanza {
    let error = StanzaError::new(
        ErrorType::Cancel,
        DefinedCondition::ServiceUnavailable,
        "en",
        "Not supported by this client",
    );
    let mut iq = Iq::from_error(id, error);
    if let Some(to) = to {
        iq = iq.with_to(to);
    }
    iq.into()
}

/// Service Discovery (XEP-0030) info about this client.
fn disco_info(node: Option<String>) -> DiscoInfoResult {
    let client_type = if cfg!(target_os = "android") {
        "phone"
    } else {
        "pc"
    };
    DiscoInfoResult {
        node,
        identities: vec![Identity::new("client", client_type, "en", "Conflux")],
        features: [
            ns::DISCO_INFO,
            ns::PING,
            ns::MUC,
            ns::CARBONS,
            ns::MAM,
            ns::SID,
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        extensions: vec![],
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use conflux_core::{AccountId, LoginRequest, Protocol, StartMode, Storage, account_channels};

    use super::*;

    /// tokio-xmpp retries failed connections forever; a first sign-in must
    /// fail promptly instead.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn login_fails_when_the_server_is_unreachable() {
        // A port that was just free: connecting is refused.
        let port = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path().to_owned(), false).unwrap();
        let (tx, rx) = async_channel::unbounded();
        let mode = StartMode::Login(LoginRequest {
            protocol: Protocol::Xmpp,
            user: "alice@example.org".into(),
            server: format!("127.0.0.1:{port}"),
            password: "secret".into(),
        });
        let (_handle, ctx) =
            account_channels(AccountId::generate(Protocol::Xmpp), mode, tx, storage);
        let task = tokio::spawn(run(ctx));

        let failure = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match rx.recv().await.unwrap().1 {
                    BackendEvent::LoginFailed(reason) => break reason,
                    BackendEvent::LoggedIn { .. } => panic!("logged in"),
                    _ => {}
                }
            }
        })
        .await
        .expect("no LoginFailed within 10s");
        assert!(failure.contains("cannot reach"), "{failure}");
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("session did not end")
            .unwrap();
    }
}
