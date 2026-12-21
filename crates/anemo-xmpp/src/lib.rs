//! XMPP backend for Anemo, built on tokio-xmpp and xmpp-parsers.
//!
//! One account is one [`run`] task holding one client connection. The
//! client handles STARTTLS, SASL, resource binding, reconnection and Stream
//! Management (XEP-0198); this module implements the IM layer: roster and
//! presence, one-to-one chat, Message Carbons, MAM history, MUC, chat
//! states, delivery receipts and displayed markers, corrections,
//! retractions, reactions and replies.

mod account;
mod avatar;
mod blocking;
mod bosh;
mod connection;
mod connector;
mod directory;
mod framing;
mod hibernate;
mod hostmeta;
mod manage;
mod mds;
mod media;
mod moderation;
mod muc;
mod notify;
mod omemo;
mod parse;
mod pm;
mod presence;
mod preview;
mod push;
mod search;
mod timeline;
mod websocket;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use web_time::Instant;

use anemo_core::media::PREVIEW_LIMIT;
use anemo_core::{
    Attachment, BackendCommand, BackendContext, BackendEvent, ContactStatus, Conversation,
    ConversationId, ConversationKind, LocalFile, Message, MessageKind, MessageState, NotifyLevel,
    Presence as Availability, Protocol, StartMode, StoredAccount, format_size, now_ms, secret_keys,
};
use anyhow::{Context as _, Result, anyhow};
use futures_util::StreamExt as _;
use tokio::sync::mpsc;
use tokio_xmpp::jid::{BareJid, FullJid, Jid};
use tokio_xmpp::minidom::Element;
use tokio_xmpp::minidom::rxml::xml_ncname;
use tokio_xmpp::parsers::carbons;
use tokio_xmpp::parsers::chatstates::ChatState;
use tokio_xmpp::parsers::data_forms::{DataForm, DataFormType, Field};
use tokio_xmpp::parsers::disco::{
    DiscoInfoQuery, DiscoInfoResult, DiscoItemsQuery, DiscoItemsResult, Identity,
};
use tokio_xmpp::parsers::displayed_markers::{Displayed, Markable};
use tokio_xmpp::parsers::http_upload::{SlotRequest, SlotResult};
use tokio_xmpp::parsers::iq::Iq;
use tokio_xmpp::parsers::mam;
use tokio_xmpp::parsers::message::{Id as MessageId, Lang, Message as XmppMessage, MessageType};
use tokio_xmpp::parsers::message_correct::Replace;
use tokio_xmpp::parsers::ns;
use tokio_xmpp::parsers::oob::Oob;
use tokio_xmpp::parsers::presence::{Presence, Show, Type as PresenceType};
use tokio_xmpp::parsers::reactions::{Reaction as XmppReaction, Reactions};
use tokio_xmpp::parsers::receipts;
use tokio_xmpp::parsers::roster::{Ask, Item as RosterItem, Roster, Subscription};
use tokio_xmpp::parsers::rsm::SetQuery;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, ErrorType, StanzaError};
use tokio_xmpp::parsers::stanza_id::OriginId;
use tokio_xmpp::{Event, Stanza};

use crate::connection::Connection;
use crate::connector::{Attempt, ReportingConnector};
use crate::muc::{MucSession, Room};
use crate::omemo::{Incoming, OmemoSession, QueuedSend};
use crate::parse::{
    Action, Envelope, NS_FALLBACK, NS_REPLY, NS_RETRACT, ParseContext, Parsed, ReplyRef,
};
use crate::timeline::Timelines;

/// Messages requested per MAM page.
const MAM_PAGE: usize = 30;
/// The content type of encrypted uploads.
const ENCRYPTED_MIME: &str = "application/octet-stream";
/// Names Anemo in entity capabilities (XEP-0115), which every contact
/// sees.
const CAPS_NODE: &str = "https://anemo.im";
/// How long a send may wait for the transport before it counts as failed.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
/// A "composing" chat state older than this is treated as stale: senders
/// switch to "paused" after 30 s (XEP-0085 §5.2), unless they went away.
const TYPING_EXPIRY: Duration = Duration::from_secs(40);
/// Message Processing Hints (XEP-0334).
const NS_HINTS: &str = "urn:xmpp:hints";
/// Message Reactions (XEP-0444).
const NS_REACTIONS: &str = "urn:xmpp:reactions:0";
/// Last Message Correction (XEP-0308).
const NS_CORRECT: &str = "urn:xmpp:message-correct:0";
/// IQ id of the server's disco#items query for an upload service.
const UPLOAD_ITEMS: &str = "upload-items";
/// The body a retraction carries for clients without XEP-0424.
const RETRACT_FALLBACK: &str =
    "This person attempted to retract a previous message, but it's unsupported by your client.";

/// Runs one XMPP account until it logs out, shuts down or the UI goes away.
pub async fn run(ctx: BackendContext) {
    let events = ctx.events.clone();
    if let StartMode::Login(request) = &ctx.mode
        && request.register
    {
        events.send(BackendEvent::Status("Creating the account…".into()));
        let created = async {
            let own =
                BareJid::new(request.user.trim()).context("enter a JID like you@example.org")?;
            account::register(&own, request.server.trim(), &request.password).await
        };
        if let Err(e) = created.await {
            events.send(BackendEvent::LoginFailed(format!("{e:#}")));
            return;
        }
    }
    match Session::start(ctx) {
        Ok(session) => session.run().await,
        Err(e) => {
            events.send(BackendEvent::LoginFailed(format!("{e:#}")));
        }
    }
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

/// An HTTP File Upload (XEP-0363) service.
#[derive(Clone)]
struct UploadService {
    jid: Jid,
    /// Largest file it accepts, if it says.
    max_size: Option<u64>,
}

/// A file waiting for its upload slot.
struct PendingUpload {
    conversation: BareJid,
    /// The id of its local echo, which the sent message keeps.
    id: String,
    file: LocalFile,
    /// Encrypt the file and share it in an OMEMO message (XEP-0454).
    encrypt: bool,
}

/// Where an attachment's content is.
enum MediaSource {
    /// An own upload, still on disk.
    Local(PathBuf),
    Url(String),
}

/// Results of work the session spawned.
enum Internal {
    Uploaded {
        conversation: BareJid,
        id: String,
        url: String,
        /// The key of an encrypted upload, for its `aesgcm://` link.
        fragment: Option<String>,
    },
    UploadFailed {
        conversation: BareJid,
        id: String,
        error: String,
    },
    /// A file to forward was downloaded to `path`: send it.
    Forward { to: BareJid, path: PathBuf },
}

struct Session {
    ctx: BackendContext,
    client: Connection,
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
    /// Which message supplies the preview, independent of its timestamp.
    latest: HashMap<BareJid, String>,
    answers: notify::Answers,
    rooms: HashMap<BareJid, Room>,
    open: HashSet<BareJid>,
    history: HashMap<BareJid, History_>,
    /// MAM queries in flight, by query id.
    mam_queries: HashMap<String, MamQuery>,
    /// Query id by IQ id, to match the final `<fin/>` result.
    mam_iqs: HashMap<String, String>,
    /// Sent messages not yet confirmed, for error reporting.
    pending: HashMap<String, BareJid>,
    /// Messages seen this session, for corrections, reactions and replies.
    timelines: Timelines,
    http: reqwest::Client,
    upload: Option<UploadService>,
    /// disco#info queries looking for an upload service.
    upload_probes: HashSet<String>,
    /// The server has not yet said what services it offers.
    awaiting_items: bool,
    /// Uploads waiting for a slot, by IQ id.
    slots: HashMap<String, PendingUpload>,
    /// The local file of each own upload, by message id, so it shows
    /// without downloading it again.
    uploads: HashMap<String, PathBuf>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    internal: mpsc::UnboundedReceiver<Internal>,
    /// Roster subscription of each contact.
    subscriptions: HashMap<BareJid, Subscription>,
    /// The roster groups of each contact, kept when renaming them.
    roster_groups: HashMap<BareJid, Vec<tokio_xmpp::parsers::roster::Group>>,
    /// Contacts we asked to see the presence of, who have not answered.
    asking: HashSet<BareJid>,
    /// Who asked to see our presence and waits for the user's answer. The
    /// server delivers these again with every new stream until answered.
    requests: HashSet<BareJid>,
    /// The available resources of each contact, with their availability.
    resources: HashMap<BareJid, HashMap<String, Availability>>,
    /// The status messages of contacts' resources that give one.
    statuses: HashMap<BareJid, HashMap<String, String>>,
    /// The availability and status message the user chose.
    own_presence: anemo_core::OwnPresence,
    /// The app is in the background, so the server may hold back presence
    /// and chat states (XEP-0352).
    in_background: bool,
    /// Who is typing in each conversation, and since when.
    typing: HashMap<BareJid, Vec<(String, Instant)>>,
    /// The id of the latest markable message per conversation that has not
    /// been marked displayed yet.
    unmarked: HashMap<BareJid, String>,
    /// The chat state last sent to each conversation.
    sent_states: HashMap<BareJid, ChatState>,
    /// OMEMO state and the fetches and messages waiting on it.
    e2e: OmemoSession,
    /// Room lookups, invitations and bookmarks.
    muc: MucSession,
    /// Notification levels the user chose, by conversation.
    notify_levels: HashMap<BareJid, NotifyLevel>,
    /// Push through a push app server (XEP-0357).
    push: push::PushSession,
    /// When this session started, in milliseconds since the Unix epoch.
    started_ms: i64,
    counter: u64,
    /// The session an earlier run left to the server, until the stream
    /// resumes it or a new one replaces it.
    saved_session: Option<hibernate::SavedSession>,
    /// Pictures of contacts, rooms and the user.
    avatars: avatar::AvatarSession,
    mds: mds::MdsSession,
    moderation: moderation::ModerationSession,
    /// Searches of the archive.
    search: search::SearchSession,
    /// The people the user blocked (XEP-0191).
    blocking: blocking::BlockSession,
    /// Changes to the account and its picture.
    account: account::AccountSession,
    /// The public rooms the user is browsing.
    directory: directory::DirectorySession,
}

impl Session {
    fn start(ctx: BackendContext) -> Result<Self> {
        let (user, server, password) = match &ctx.mode {
            StartMode::Login(request) => (
                request.user.trim().to_owned(),
                request.server.trim().to_owned(),
                request.password.clone(),
            ),
            StartMode::QrLogin(_) => anyhow::bail!("QR sign-in is only available for Matrix"),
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
        let saved_session = match ctx.mode {
            StartMode::Restore => hibernate::take_saved(&ctx.storage, &ctx.account),
            StartMode::Login(_) | StartMode::QrLogin(_) => None,
        };
        let resource = hibernate::resource(&ctx.account);
        let saved_stream = saved_session.as_ref().map(|s| s.stream.clone());
        let (client, attempts) = connect(&own, &resource, &server, &password, saved_stream)?;
        let (internal_tx, internal) = mpsc::unbounded_channel();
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
            latest: HashMap::new(),
            answers: Default::default(),
            rooms: HashMap::new(),
            open: HashSet::new(),
            history: HashMap::new(),
            mam_queries: HashMap::new(),
            mam_iqs: HashMap::new(),
            pending: HashMap::new(),
            timelines: Timelines::default(),
            http: media::client(),
            upload: None,
            upload_probes: HashSet::new(),
            awaiting_items: false,
            slots: HashMap::new(),
            uploads: HashMap::new(),
            internal_tx,
            internal,
            subscriptions: HashMap::new(),
            roster_groups: HashMap::new(),
            asking: HashSet::new(),
            requests: HashSet::new(),
            resources: HashMap::new(),
            statuses: HashMap::new(),
            own_presence: anemo_core::OwnPresence {
                presence: Availability::Online,
                status: None,
            },
            in_background: false,
            typing: HashMap::new(),
            unmarked: HashMap::new(),
            sent_states: HashMap::new(),
            e2e: OmemoSession::default(),
            muc: MucSession::default(),
            notify_levels: HashMap::new(),
            push: push::PushSession::default(),
            started_ms: now_ms(),
            counter: 0,
            saved_session,
            avatars: avatar::AvatarSession::default(),
            mds: mds::MdsSession::default(),
            moderation: moderation::ModerationSession::default(),
            directory: directory::DirectorySession::default(),
            search: search::SearchSession::default(),
            blocking: blocking::BlockSession::default(),
            account: account::AccountSession::default(),
        })
    }

    async fn run(mut self) {
        self.load_notify_levels();
        self.load_own_presence();
        self.load_answers();
        self.load_rooms();
        self.load_avatars();
        let mut tick = anemo_core::rt::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    self.expire_typing();
                    if let Err(e) = self.pump_queue().await {
                        log::warn!("xmpp: {e:#}");
                    }
                    self.save_omemo_history();
                }
                event = self.client.next() => {
                    let Some(event) = event else { break };
                    match self.handle_event(event).await {
                        Ok(true) => {}
                        Ok(false) => return,
                        Err(e) => log::warn!("xmpp: {e:#}"),
                    }
                    // The server closed the account: nothing is left to sign in to.
                    if self.account.removed {
                        self.logout().await;
                        return;
                    }
                }
                Some(internal) = self.internal.recv() => {
                    if let Err(e) = self.on_internal(internal).await {
                        self.ctx.events.error(format!("{e:#}"));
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
        self.save_omemo_history();
        if self.should_hibernate() {
            // Pushes wake the app for what arrives; the next run resumes.
            self.save_session();
            self.client.hibernate().await;
        } else {
            self.forget_session();
            self.client.send_end().await;
        }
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
                let reconnected = self.ever_online;
                if !self.ever_online {
                    self.ever_online = true;
                    self.on_first_login()?;
                    self.open_omemo();
                }
                self.ctx.events.send(BackendEvent::Status(String::new()));
                let saved = self.saved_session.take();
                if !resumed {
                    if reconnected {
                        self.forget_stream_state();
                    }
                    self.push_stream_started();
                    self.on_new_stream().await?;
                    self.fetch_waiting_avatars().await?;
                } else if let Some(saved) = saved {
                    // A stream an earlier run left to the server.
                    log::info!("resumed the session left to the server");
                    self.restore_session(saved);
                    self.push_stream_started();
                    self.on_resumed_stream().await?;
                }
            }
            // The connection dropped (see `Connection`). Sign-in failures
            // come from the connection attempts instead. The stream may
            // still resume, so its state is kept until a new one starts.
            Event::Disconnected(error) => {
                // A server may close the stream of an account it closed
                // instead of answering (XEP-0077 §3.2).
                if self.account.removing() {
                    self.account.removed = true;
                    return Ok(true);
                }
                if let Some(reason) = stream_error_reason(&error) {
                    log::warn!("xmpp: {error}");
                    self.ctx.events.send(BackendEvent::Disconnected(reason));
                } else if self.ever_online {
                    self.ctx.events.send(BackendEvent::Disconnected(
                        "connection lost; reconnecting".into(),
                    ));
                }
            }
            Event::Stanza(Stanza::Message(message)) => self.on_message(message).await?,
            Event::Stanza(Stanza::Iq(iq)) => self.on_iq(iq).await?,
            Event::Stanza(Stanza::Presence(presence)) => self.on_presence(presence).await?,
        }
        Ok(true)
    }

    /// Forgets what a lost stream told us, before a new one starts in its
    /// place: rooms must be joined again, and contacts' presence and typing
    /// come anew. (A resumed stream keeps all of it: the server replays
    /// what was missed.)
    fn forget_stream_state(&mut self) {
        for room in self.rooms.values_mut() {
            room.joined = false;
            room.info_ready = false;
            room.occupants.clear();
            room.powers.clear();
        }
        self.answers.roster_ready = false;
        self.resources.clear();
        self.statuses.clear();
        let contacts: Vec<BareJid> = self.roster.keys().cloned().collect();
        for jid in contacts {
            self.update_contact(&jid);
        }
        for (jid, typing) in std::mem::take(&mut self.typing) {
            if !typing.is_empty() {
                self.send_typing(&jid);
            }
        }
        self.sent_states.clear();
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
        // Anemo changes the password and closes the account itself.
        self.ctx.events.send(BackendEvent::AccountPage(None));
        Ok(())
    }

    /// Takes up the stream again with the password just changed, so that
    /// later reconnections sign in with it: the current stream is left to
    /// the server and resumed by a connection that knows the new password,
    /// or replaced by a new one where it cannot be resumed.
    fn reconnect_with_password(&mut self) -> Result<()> {
        let saved = self.client.resumption();
        let resource = hibernate::resource(&self.ctx.account);
        let (client, attempts) =
            connect(&self.own, &resource, &self.server, &self.password, saved)?;
        let old = std::mem::replace(&mut self.client, client);
        self.client
            .set_inactive(self.in_background || self.push.woken);
        self.attempts = attempts;
        self.attempts_since_online = 0;
        self.last_attempt_failed = false;
        anemo_core::rt::spawn(old.hibernate());
        Ok(())
    }

    /// Session setup after a fresh (not resumed) stream: presence, roster,
    /// carbons, and rejoining rooms.
    async fn on_new_stream(&mut self) -> Result<()> {
        let presence = self.own_available();
        self.send(presence.into()).await?;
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
        self.discover_services().await?;
        self.blocking_stream_started().await?;
        self.rooms_stream_started().await?;
        self.mds_stream_started().await?;
        self.omemo_stream_started().await
    }

    /// Setup after resuming a stream an earlier run left, which keeps our
    /// presence, Message Carbons and rooms: learn the rest anew.
    async fn on_resumed_stream(&mut self) -> Result<()> {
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
        self.discover_services().await?;
        // Blocks made while this run was away came as pushes to no one.
        self.blocking_stream_started().await?;
        // Joins only rooms the session is not in, such as new bookmarks.
        self.rooms_stream_started().await?;
        let joined: Vec<BareJid> = self
            .rooms
            .iter()
            .filter(|(_, room)| room.joined)
            .map(|(jid, _)| jid.clone())
            .collect();
        for jid in joined {
            self.request_room_info(&jid).await?;
        }
        self.mds_stream_started().await?;
        self.omemo_stream_started().await
    }

    /// Looks for the server's services, such as HTTP File Upload and push.
    async fn discover_services(&mut self) -> Result<()> {
        // Look for an HTTP File Upload service: the server itself, or one
        // of its items (XEP-0363 §2).
        let domain = Jid::from(BareJid::from_parts(None, self.own.domain()));
        self.awaiting_items = true;
        self.send(
            Iq::from_get(
                UPLOAD_ITEMS,
                DiscoItemsQuery {
                    node: None,
                    rsm: None,
                },
            )
            .with_to(domain.clone())
            .into(),
        )
        .await?;
        self.probe_upload(domain).await
    }

    async fn on_message(&mut self, message: XmppMessage) -> Result<()> {
        if message.type_ == MessageType::Error {
            self.on_message_error(&message);
            return Ok(());
        }
        if self.on_avatar_event(&message)
            || self.on_mds_event(&message)
            || self.on_bookmarks_event(&message).await?
            || self.on_pep_event(&message).await?
        {
            return Ok(());
        }
        if self.on_invitation(&message) || self.on_room_notice(&message).await? {
            return Ok(());
        }
        let mut unwrapped = parse::unwrap(message, &self.own);
        if let Envelope::Archive {
            query_id: Some(query_id),
            ..
        } = &unwrapped.envelope
            && self.search.is_search(query_id)
        {
            self.on_search_result(unwrapped);
            return Ok(());
        }
        let mut archive_query = None;
        if let Envelope::Archive {
            query_id, archive, ..
        } = &unwrapped.envelope
        {
            // Only accept results for queries we made, from the archive we asked.
            let Some(query) = query_id.as_ref().and_then(|q| self.mam_queries.get(q)) else {
                return Ok(());
            };
            if &query.archive != archive {
                return Ok(());
            }
            archive_query = Some(query.conversation.clone());
        }
        let live = unwrapped.envelope != Envelope::CarbonSent && archive_query.is_none();
        let sender = self.real_sender(&unwrapped.message, archive_query.is_some());
        let incoming = self
            .decrypt_incoming(&mut unwrapped.message, sender.as_ref())
            .await;
        if incoming == Incoming::KeysOnly {
            return Ok(());
        }
        // OMEMO 2 puts the body inside the envelope. Evaluate markable
        // messages after decryption, once the actual body is available.
        match unwrapped.envelope {
            Envelope::Live => self.on_signals(&unwrapped.message, true).await?,
            Envelope::CarbonReceived => self.on_signals(&unwrapped.message, false).await?,
            Envelope::CarbonSent | Envelope::Archive { .. } => {}
        }
        let rooms = &self.rooms;
        let roster = &self.roster;
        let room_nick = |jid: &BareJid| rooms.get(jid).map(|r| r.nick.clone());
        let contact_name = |jid: &BareJid| roster.get(jid).map(|c| c.name.clone());
        let cx = ParseContext {
            own: &self.own,
            room_nick: &room_nick,
            contact_name: &contact_name,
        };
        let Some(mut parsed) = parse::parse(unwrapped, &cx) else {
            return Ok(());
        };
        match incoming {
            Incoming::Decrypted => parsed.message.encrypted = true,
            Incoming::Failed => {
                parsed.message.encrypted = true;
                parsed.message.kind = anemo_core::MessageKind::Undecryptable;
            }
            Incoming::Plain | Incoming::KeysOnly => {}
        }
        if let Some(expected) = &archive_query
            && *expected != parsed.conversation
        {
            return Ok(());
        }
        // Anyone may write an occupant id: only rooms that set it replace
        // what the sender wrote (XEP-0421 §4).
        if !self
            .rooms
            .get(&parsed.conversation)
            .is_some_and(|r| r.occupant_ids)
        {
            parsed.occupant_id = None;
        }
        // The user's own, from before a nickname change too.
        if parsed.occupant_id.is_some()
            && parsed.occupant_id.as_ref()
                == self
                    .rooms
                    .get(&parsed.conversation)
                    .and_then(|r| r.own_occupant_id.as_ref())
        {
            parsed.message.own = true;
        }
        if parsed.message.sender_avatar.is_none() {
            parsed.message.sender_avatar = sender.as_ref().and_then(|j| self.avatar_of(j));
        }
        self.pending.remove(&parsed.message.id);
        if archive_query.is_none() && parsed.action == Action::New {
            let seen = self
                .timelines
                .get(&parsed.conversation, &parsed.message.id)
                .is_some();
            if !seen {
                self.touch_conversation(&parsed.conversation, parsed.group, &parsed.message, live);
            }
            if live && !seen {
                self.notify_message(&parsed.conversation, parsed.group, &parsed.message);
            }
        }
        self.apply(parsed);
        Ok(())
    }

    /// Records a message or an action on one, and shows what changed.
    fn apply(&mut self, mut parsed: Parsed) {
        if parsed.message.sender_avatar.is_none() {
            parsed.message.sender_avatar = self.sender_avatar(&parsed);
        }
        let conversation = parsed.conversation.clone();
        let own_sender = self.own_sender(&conversation);
        let group = parsed.group;
        let messages = self.timelines.apply(parsed, &own_sender);
        for message in &messages {
            let deleted = message.kind == anemo_core::MessageKind::Redacted;
            if deleted && message.own {
                self.uploads.remove(&message.id);
            }
            if (deleted || message.edited) && self.latest.get(&conversation) == Some(&message.id) {
                self.touch_conversation(&conversation, group, message, false);
            }
        }
        if !messages.is_empty() {
            self.ctx.events.send(BackendEvent::MessagesUpserted {
                conversation: ConversationId(conversation.to_string()),
                messages,
            });
        }
    }

    /// The picture of who sent a message: ours, a contact's, or a room
    /// occupant's when the room tells us their real address.
    fn sender_avatar(&self, parsed: &Parsed) -> Option<String> {
        if parsed.message.own {
            return self.avatar_of(&self.own);
        }
        let sender = if parsed.group {
            let nick = parsed.message.sender_id.rsplit_once('/')?.1;
            self.occupant_jid(&parsed.conversation, nick)?
        } else {
            BareJid::new(&parsed.message.sender_id).ok()?
        };
        self.avatar_of(&sender)
    }

    /// Our sender id in a conversation: our occupant JID in a room, our
    /// bare JID elsewhere.
    fn own_sender(&self, conversation: &BareJid) -> String {
        match self.rooms.get(conversation) {
            Some(room) => format!("{conversation}/{}", room.nick),
            None => self.own.to_string(),
        }
    }

    /// Applies one of our own actions locally, as the server will not echo
    /// it outside rooms.
    fn apply_own(&mut self, conversation: &BareJid, action: Action, body: String) {
        let own_sender = self.own_sender(conversation);
        let mut message = Message::text(self.next_id("local"), own_sender, body, now_ms());
        message.own = true;
        self.apply(Parsed {
            conversation: conversation.clone(),
            group: self.rooms.contains_key(conversation),
            message,
            action,
            stanza_id: None,
            room_id: None,
            archive_id: None,
            occupant_id: None,
            reply: None,
            media_url: None,
        });
    }

    /// A message of ours that an edit or deletion may change.
    fn own_message(&self, conversation: &BareJid, id: &str) -> Result<Message> {
        let message = self
            .timelines
            .get(conversation, id)
            .ok_or_else(|| anyhow!("that message is no longer loaded"))?;
        // Own messages from before a nickname change are still the user's.
        if !message.own {
            anyhow::bail!("only your own messages can be changed");
        }
        Ok(message.clone())
    }

    /// The id other clients know a message by, for reactions, replies and
    /// retractions.
    fn reference(&self, conversation: &BareJid, id: &str) -> Result<String> {
        let group = self.rooms.contains_key(conversation);
        self.timelines
            .reference(conversation, id, group)
            .ok_or_else(|| {
                if group {
                    anyhow!("the room has not confirmed that message yet; try again in a moment")
                } else {
                    anyhow!("that message is no longer loaded")
                }
            })
    }

    /// Where a one-to-one conversation's messages go: the contact, or the
    /// room's occupant of a private chat.
    fn address(&self, conversation: &BareJid) -> Jid {
        match pm::occupant(conversation) {
            Some(occupant) => Jid::from(occupant),
            None => Jid::from(conversation.clone()),
        }
    }

    /// A message stanza to a conversation with a fresh id and origin-id.
    fn stanza_to(&mut self, to: &BareJid) -> (String, XmppMessage) {
        let id = self.next_id("msg");
        let stanza = self.stanza_with_id(to, &id);
        (id, stanza)
    }

    /// A message stanza to a conversation with `id` as id and origin-id.
    fn stanza_with_id(&self, to: &BareJid, id: &str) -> XmppMessage {
        let mut stanza = if self.rooms.contains_key(to) {
            XmppMessage::groupchat(Some(Jid::from(to.clone())))
        } else {
            XmppMessage::chat(Some(self.address(to)))
        };
        if pm::occupant(to).is_some() {
            stanza.payloads.push(pm::marker());
        }
        stanza.id = Some(MessageId(id.to_owned()));
        stanza.payloads.push(OriginId { id: id.to_owned() }.into());
        stanza
    }

    async fn toggle_reaction(&mut self, to: BareJid, id: String, key: String) -> Result<()> {
        let target = self.reference(&to, &id)?;
        let own_sender = self.own_sender(&to);
        let mut keys = self.timelines.reactions_of(&to, &id, &own_sender);
        match keys.iter().position(|k| *k == key) {
            Some(i) => {
                keys.remove(i);
            }
            None => keys.push(key),
        }
        let (_, mut stanza) = self.stanza_to(&to);
        stanza.payloads.push(
            Reactions {
                id: target.clone(),
                reactions: keys
                    .iter()
                    .map(|k| XmppReaction { emoji: k.clone() })
                    .collect(),
            }
            .into(),
        );
        stanza.payloads.push(hint("store"));
        self.send(stanza.into()).await?;
        self.apply_own(&to, Action::Reactions { target, keys }, String::new());
        Ok(())
    }

    async fn edit_message(&mut self, to: BareJid, id: String, body: String) -> Result<()> {
        self.require_encryption_state()?;
        let original = self.own_message(&to, &id)?;
        if original.kind == anemo_core::MessageKind::Redacted {
            anyhow::bail!("that message was deleted");
        }
        let target = self
            .timelines
            .correction_reference(&to, &id)
            .ok_or_else(|| anyhow!("that message is no longer loaded"))?;
        let (id, mut stanza) = self.stanza_to(&to);
        stanza.payloads.push(
            Replace {
                id: MessageId(target.clone()),
            }
            .into(),
        );
        if self.encryption_enabled(&to) {
            self.apply_own(&to, Action::Correction { target }, body.clone());
            return self
                .queue_encrypted(QueuedSend {
                    to,
                    id,
                    stanza,
                    body,
                    deadline: Self::key_deadline(),
                })
                .await;
        }
        stanza.bodies.insert(Lang(String::new()), body.clone());
        self.send(stanza.into()).await?;
        self.apply_own(&to, Action::Correction { target }, body);
        Ok(())
    }

    async fn delete_message(&mut self, to: BareJid, id: String) -> Result<()> {
        let theirs = self.timelines.get(&to, &id).is_some_and(|m| !m.own);
        if theirs && self.rooms.contains_key(&to) {
            return self.moderate_message(to, &id).await;
        }
        self.own_message(&to, &id)?;
        let target = self.reference(&to, &id)?;
        let (_, mut stanza) = self.stanza_to(&to);
        stanza
            .bodies
            .insert(Lang(String::new()), RETRACT_FALLBACK.to_owned());
        stanza.payloads.push(
            Element::builder("retract", NS_RETRACT)
                .attr(xml_ncname!("id").into(), target.as_str())
                .build(),
        );
        stanza.payloads.push(
            Element::builder("fallback", NS_FALLBACK)
                .attr(xml_ncname!("for").into(), NS_RETRACT)
                .build(),
        );
        stanza.payloads.push(hint("store"));
        self.send(stanza.into()).await?;
        self.apply_own(&to, Action::Retraction { target }, String::new());
        Ok(())
    }

    /// Handles chat states, receipts and markers of a received message.
    /// `direct` is false for a carbon of a message another of our clients
    /// received: that client answers the receipt request.
    async fn on_signals(&mut self, message: &XmppMessage, direct: bool) -> Result<()> {
        let signals = parse::signals(message);
        let Some(from) = message.from.clone() else {
            return Ok(());
        };
        // A private message's signals belong to its own conversation.
        let private = from
            .try_as_full()
            .ok()
            .filter(|o| {
                message.type_ != MessageType::Groupchat && self.rooms.contains_key(&o.to_bare())
            })
            .and_then(pm::key);
        let peer = private.clone().unwrap_or_else(|| from.to_bare());
        let has_body = !message.bodies.is_empty();
        let typing = match signals.chat_state {
            Some(state) => Some(state == ChatState::Composing),
            // A message ends composing even without a chat state.
            None => has_body.then_some(false),
        };
        match message.type_ {
            MessageType::Groupchat => {
                let Some(room) = self.rooms.get(&peer) else {
                    return Ok(());
                };
                let Some(nick) = from.resource().map(|r| r.to_string()) else {
                    return Ok(());
                };
                if nick != room.nick
                    && let Some(typing) = typing
                {
                    self.set_typing(&peer, nick, typing);
                }
            }
            MessageType::Chat | MessageType::Normal => {
                if peer == self.own || self.rooms.contains_key(&peer) {
                    return Ok(());
                }
                if let Some(typing) = typing {
                    let name = match &private {
                        Some(_) => from.resource().map(|r| r.to_string()).unwrap_or_default(),
                        None => self.contact_name(&peer),
                    };
                    self.set_typing(&peer, name, typing);
                }
                let conversation = ConversationId(peer.to_string());
                if let Some(id) = signals.received {
                    self.ctx.events.send(BackendEvent::Receipt {
                        conversation: conversation.clone(),
                        message_id: id,
                        state: MessageState::Delivered,
                    });
                }
                if let Some(id) = signals.displayed {
                    self.ctx.events.send(BackendEvent::Receipt {
                        conversation,
                        message_id: id,
                        state: MessageState::Read,
                    });
                }
                let Some(id) = message.id.as_ref().filter(|_| has_body) else {
                    return Ok(());
                };
                if signals.markable {
                    self.unmarked.insert(peer.clone(), id.0.clone());
                }
                if direct && signals.wants_receipt && self.shares_presence(&peer) {
                    let receipt = XmppMessage::chat(Some(from))
                        .with_payload(receipts::Received { id: id.0.clone() });
                    self.send(receipt.into()).await?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn contact_name(&self, jid: &BareJid) -> String {
        self.roster
            .get(jid)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| jid.to_string())
    }

    /// Records whether `name` is typing in `conversation`, and tells the UI
    /// if that changed.
    fn set_typing(&mut self, conversation: &BareJid, name: String, typing: bool) {
        let list = self.typing.entry(conversation.clone()).or_default();
        let was = list.iter().any(|(n, _)| *n == name);
        list.retain(|(n, _)| *n != name);
        if typing {
            list.push((name, Instant::now()));
        }
        if was != typing {
            self.send_typing(conversation);
        }
    }

    fn send_typing(&self, conversation: &BareJid) {
        let users = self
            .typing
            .get(conversation)
            .map(|list| list.iter().map(|(name, _)| name.clone()).collect())
            .unwrap_or_default();
        self.ctx.events.send(BackendEvent::Typing {
            conversation: ConversationId(conversation.to_string()),
            users,
        });
    }

    /// Forgets "composing" states the sender never ended.
    fn expire_typing(&mut self) {
        let mut changed = Vec::new();
        for (jid, list) in &mut self.typing {
            let before = list.len();
            list.retain(|(_, since)| since.elapsed() < TYPING_EXPIRY);
            if list.len() != before {
                changed.push(jid.clone());
            }
        }
        for jid in changed {
            self.send_typing(&jid);
        }
    }

    /// Whether the contact may see our presence. Typing notifications,
    /// receipts and markers reveal that we are online, so only such
    /// contacts get them (XEP-0184 §8).
    fn shares_presence(&self, jid: &BareJid) -> bool {
        matches!(
            self.subscriptions.get(jid),
            Some(Subscription::From | Subscription::Both)
        )
    }

    /// A contact's availability: the most available of their resources, or
    /// offline when we are subscribed but none is online.
    fn availability(&self, jid: &BareJid) -> Option<Availability> {
        let online = self
            .resources
            .get(jid)
            .and_then(|resources| resources.values().max().copied());
        let subscribed = matches!(
            self.subscriptions.get(jid),
            Some(Subscription::To | Subscription::Both)
        );
        online.or(subscribed.then_some(Availability::Offline))
    }

    /// Whether the user added a contact, asked to, or neither.
    fn contact_status(&self, jid: &BareJid) -> ContactStatus {
        match self.subscriptions.get(jid) {
            Some(Subscription::To | Subscription::Both) => ContactStatus::Added,
            _ if self.asking.contains(jid) => ContactStatus::Requested,
            _ => ContactStatus::NotAdded,
        }
    }

    /// A new one-to-one conversation with what we know of the contact.
    fn direct_conversation(&self, jid: &BareJid, name: &str) -> Conversation {
        if let Some(occupant) = pm::occupant(jid) {
            // Not a contact: nothing to add or ask, nor presence to share.
            let mut conversation = Conversation::new(
                jid.as_str(),
                self.private_chat_name(&occupant),
                ConversationKind::Direct,
            );
            conversation.notify = self.notify_level(jid);
            return conversation;
        }
        let mut conversation = Conversation::new(jid.as_str(), name, ConversationKind::Direct);
        conversation.presence = self.availability(jid);
        conversation.status = self.contact_status_text(jid);
        conversation.contact = Some(self.contact_status(jid));
        conversation.contact_request = self.requests.contains(jid);
        conversation.encrypted = self.encryption_enabled(jid);
        conversation.notify = self.notify_level(jid);
        conversation.avatar = self.avatar_of(jid);
        conversation
    }

    /// Recomputes a one-to-one conversation's presence and contact state,
    /// and reports a change.
    fn update_contact(&mut self, jid: &BareJid) {
        if pm::occupant(jid).is_some() {
            return;
        }
        let presence = self.availability(jid);
        let status = self.contact_status_text(jid);
        let contact = Some(self.contact_status(jid));
        let request = self.requests.contains(jid);
        if let Some(entry) = self.roster.get_mut(jid)
            && (
                entry.presence,
                &entry.status,
                entry.contact,
                entry.contact_request,
            ) != (presence, &status, contact, request)
        {
            entry.presence = presence;
            entry.status = status;
            entry.contact = contact;
            entry.contact_request = request;
            self.ctx
                .events
                .send(BackendEvent::ConversationUpserted(entry.clone()));
        }
    }

    fn on_message_error(&mut self, message: &XmppMessage) {
        let Some(id) = message.id.as_ref().map(|i| i.0.clone()) else {
            return;
        };
        if let Some(conversation) = self.pending.remove(&id) {
            let own_sender = self.own_sender(&conversation);
            if let Some(failed) =
                self.timelines
                    .set_state(&conversation, &id, MessageState::Failed, &own_sender)
            {
                self.ctx.events.send(BackendEvent::MessagesUpserted {
                    conversation: ConversationId(conversation.to_string()),
                    messages: vec![failed],
                });
            }
        }
    }

    /// Updates the conversation preview, creating it for unknown senders.
    fn touch_conversation(&mut self, jid: &BareJid, group: bool, message: &Message, live: bool) {
        self.latest.insert(jid.clone(), message.id.clone());
        let open = self.open.contains(jid);
        let action = message.kind == anemo_core::MessageKind::Emote;
        let conversation = if group {
            let preview = match action {
                true => format!("{} {}", message.sender_name, message.body),
                false => format!("{}: {}", message.sender_name, message.preview()),
            };
            if let Some(room) = self.rooms.get_mut(jid) {
                room.preview = Some((preview, message.timestamp_ms));
                if live && !message.own && !open {
                    room.unread = room.unread.saturating_add(1);
                    if anemo_core::mentions(&message.body, &room.nick) {
                        room.mentions = room.mentions.saturating_add(1);
                    }
                }
            }
            self.room_conversation(jid)
        } else {
            let encrypted = self.encryption_enabled(jid);
            let fresh = self.direct_conversation(jid, jid.as_str());
            let entry = self.roster.entry(jid.clone()).or_insert(fresh);
            entry.encrypted = encrypted;
            entry.last_message = Some(match action {
                true => format!("{} {}", message.sender_name, message.body),
                false => message.preview(),
            });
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
                if let Some(kind) = self.e2e.iqs.remove(&id) {
                    self.on_omemo_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.avatars.iqs.remove(&id) {
                    self.on_avatar_iq(kind, Ok(payload));
                } else if let Some(kind) = self.mds.iqs.remove(&id) {
                    self.on_mds_iq(kind, Ok(payload));
                } else if let Some(kind) = self.moderation.iqs.remove(&id) {
                    self.on_moderation_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.directory.iqs.remove(&id) {
                    self.on_directory_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.search.iqs.remove(&id) {
                    self.on_search_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.muc.iqs.remove(&id) {
                    self.on_muc_iq(kind, Ok(payload)).await?;
                    self.flush_answers().await;
                } else if let Some(kind) = self.push.iqs.remove(&id) {
                    self.on_push_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.blocking.iqs.remove(&id) {
                    self.on_block_iq(kind, Ok(payload));
                } else if let Some(kind) = self.account.iqs.remove(&id) {
                    self.on_account_iq(kind, Ok(payload)).await?;
                } else if id == "roster" {
                    if let Some(payload) = payload {
                        self.set_roster(Roster::try_from(payload)?, true);
                    }
                    self.answers.roster_ready = true;
                    self.flush_answers().await;
                } else if id == UPLOAD_ITEMS {
                    self.awaiting_items = false;
                    if let Some(items) = payload.and_then(|p| DiscoItemsResult::try_from(p).ok()) {
                        for item in items.items {
                            self.probe_upload(item.jid).await?;
                        }
                    }
                } else if self.upload_probes.remove(&id) {
                    if let (Some(info), Some(from)) = (
                        payload.and_then(|p| DiscoInfoResult::try_from(p).ok()),
                        from,
                    ) {
                        self.found_service(from, info);
                    }
                } else if let Some(upload) = self.slots.remove(&id) {
                    self.on_slot(upload, payload);
                } else if let Some(query_id) = self.mam_iqs.remove(&id) {
                    self.on_mam_fin(&query_id, payload, from);
                }
            }
            Iq::Error { id, error, .. } => {
                self.upload_probes.remove(&id);
                if id == UPLOAD_ITEMS {
                    self.awaiting_items = false;
                }
                if let Some(kind) = self.e2e.iqs.remove(&id) {
                    self.on_omemo_iq(kind, Err(error)).await?;
                } else if let Some(kind) = self.avatars.iqs.remove(&id) {
                    self.on_avatar_iq(kind, Err(error));
                } else if let Some(kind) = self.mds.iqs.remove(&id) {
                    self.on_mds_iq(kind, Err(error));
                } else if let Some(kind) = self.moderation.iqs.remove(&id) {
                    self.on_moderation_iq(kind, Err(error)).await?;
                } else if let Some(kind) = self.directory.iqs.remove(&id) {
                    self.on_directory_iq(kind, Err(error)).await?;
                } else if let Some(kind) = self.search.iqs.remove(&id) {
                    self.on_search_iq(kind, Err(error)).await?;
                } else if let Some(kind) = self.muc.iqs.remove(&id) {
                    self.on_muc_iq(kind, Err(error)).await?;
                } else if id == "roster" {
                    // An unavailable roster grants no permission to send
                    // displayed markers. Replies still have a destination.
                    self.subscriptions.clear();
                    self.answers.roster_ready = true;
                    self.flush_answers().await;
                } else if let Some(kind) = self.push.iqs.remove(&id) {
                    self.on_push_iq(kind, Err(error)).await?;
                } else if let Some(kind) = self.blocking.iqs.remove(&id) {
                    self.on_block_iq(kind, Err(error));
                } else if let Some(kind) = self.account.iqs.remove(&id) {
                    self.on_account_iq(kind, Err(error)).await?;
                } else if let Some(upload) = self.slots.remove(&id) {
                    let reason = reason(&error);
                    self.upload_failed(
                        &upload.conversation,
                        &upload.id,
                        &format!("The server refused to store {}: {reason}", upload.file.name),
                    );
                } else if let Some(query_id) = self.mam_iqs.remove(&id) {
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
                } else if from_server && self.on_block_push(&payload) {
                    // Blocks made by any client of the account (XEP-0191 §3.3).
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
        if !self.discovering() {
            self.create_waiting_rooms().await?;
            self.push_services_found().await;
        }
        Ok(())
    }

    /// The server's services are still being looked for.
    fn discovering(&self) -> bool {
        self.awaiting_items || !self.upload_probes.is_empty()
    }

    async fn probe_upload(&mut self, jid: Jid) -> Result<()> {
        let id = self.next_id("upload-info");
        self.upload_probes.insert(id.clone());
        self.send(
            Iq::from_get(id, DiscoInfoQuery { node: None })
                .with_to(jid)
                .into(),
        )
        .await
    }

    fn found_service(&mut self, jid: Jid, info: DiscoInfoResult) {
        let rooms = info
            .identities
            .iter()
            .any(|i| i.category == "conference" && i.type_ == "text");
        if rooms && self.muc.service.is_none() && jid.node().is_none() {
            log::info!("group chat service: {jid}");
            self.muc.service = Some(jid.to_bare());
        }
        if info.features.contains(push::NS_PUSH) && jid.node().is_none() {
            log::info!("push app server: {jid}");
            self.push.local_service = Some(jid.to_bare());
            self.push.local_key = push::signing_key(&info);
        }
        if self.upload.is_some() || !info.features.contains(ns::HTTP_UPLOAD) {
            return;
        }
        let max_size = info
            .extensions
            .iter()
            .filter(|form| form.form_type() == Some(ns::HTTP_UPLOAD))
            .flat_map(|form| &form.fields)
            .find(|field| field.var.as_deref() == Some("max-file-size"))
            .and_then(|field| field.values.first())
            .and_then(|value| value.parse().ok());
        log::info!("HTTP upload service: {jid}");
        self.upload = Some(UploadService { jid, max_size });
    }

    /// Uploads a file once the service granted a slot.
    fn on_slot(&mut self, upload: PendingUpload, payload: Option<Element>) {
        let Some(slot) = payload.and_then(|p| SlotResult::try_from(p).ok()) else {
            self.upload_failed(
                &upload.conversation,
                &upload.id,
                &format!("The server gave no upload address for {}", upload.file.name),
            );
            return;
        };
        let http = self.http.clone();
        let done = self.internal_tx.clone();
        anemo_core::rt::spawn(async move {
            let headers: Vec<(&'static str, String)> = slot
                .put
                .headers
                .iter()
                .map(|h| (h.name.as_str(), h.value.clone()))
                .collect();
            let result = async {
                let path = upload.file.path.clone();
                let body =
                    anemo_core::rt::spawn_blocking(move || anemo_core::fs::read(path)).await?;
                if upload.encrypt {
                    let (body, fragment) = anemo_omemo::payload::seal_file(&body);
                    media::upload(&http, &slot.put.url, &headers, body, ENCRYPTED_MIME).await?;
                    anyhow::Ok(Some(fragment))
                } else {
                    media::upload(&http, &slot.put.url, &headers, body, &upload.file.mime).await?;
                    Ok(None)
                }
            }
            .await;
            let _ = done.send(match result {
                Ok(fragment) => Internal::Uploaded {
                    conversation: upload.conversation,
                    id: upload.id,
                    url: slot.get.url,
                    fragment,
                },
                Err(e) => Internal::UploadFailed {
                    conversation: upload.conversation,
                    id: upload.id,
                    error: format!("Could not upload {}: {e:#}", upload.file.name),
                },
            });
        });
    }

    async fn on_internal(&mut self, internal: Internal) -> Result<()> {
        match internal {
            Internal::Forward { to, path } => self.send_file(to, path, None).await?,
            Internal::Uploaded {
                conversation,
                id,
                url,
                fragment: Some(fragment),
            } => {
                let link = match media::encrypted_link(&url, &fragment) {
                    Ok(link) => link,
                    Err(e) => {
                        self.upload_failed(&conversation, &id, &format!("{e:#}"));
                        return Ok(());
                    }
                };
                let mut stanza = self.stanza_with_id(&conversation, &id);
                stanza.payloads.push(ChatState::Active.into());
                stanza.payloads.push(receipts::Request.into());
                stanza.payloads.push(Markable.into());
                self.timelines
                    .set_media_url(&conversation, &id, link.clone());
                self.queue_encrypted(QueuedSend {
                    to: conversation,
                    id,
                    stanza,
                    body: link,
                    deadline: Self::key_deadline(),
                })
                .await?;
            }
            Internal::Uploaded {
                conversation,
                id,
                url,
                fragment: None,
            } => {
                let group = self.rooms.contains_key(&conversation);
                let mut stanza = self.stanza_with_id(&conversation, &id);
                stanza.bodies.insert(Lang(String::new()), url.clone());
                stanza.payloads.push(
                    Oob {
                        url: url.clone(),
                        desc: None,
                    }
                    .into(),
                );
                stanza.payloads.push(ChatState::Active.into());
                if !group {
                    stanza.payloads.push(receipts::Request.into());
                    stanza.payloads.push(Markable.into());
                }
                self.timelines.set_media_url(&conversation, &id, url);
                let state = match self.send(stanza.into()).await {
                    Ok(()) => {
                        self.pending.insert(id.clone(), conversation.clone());
                        if group {
                            return Ok(());
                        }
                        MessageState::Sent
                    }
                    Err(_) => MessageState::Failed,
                };
                self.show_state(&conversation, &id, state);
            }
            Internal::UploadFailed {
                conversation,
                id,
                error,
            } => self.upload_failed(&conversation, &id, &error),
        }
        Ok(())
    }

    fn upload_failed(&mut self, conversation: &BareJid, id: &str, error: &str) {
        self.show_state(conversation, id, MessageState::Failed);
        self.ctx.events.error(error);
    }

    fn show_state(&mut self, conversation: &BareJid, id: &str, state: MessageState) {
        let own_sender = self.own_sender(conversation);
        if let Some(message) = self
            .timelines
            .set_state(conversation, id, state, &own_sender)
        {
            self.ctx.events.send(BackendEvent::MessagesUpserted {
                conversation: ConversationId(conversation.to_string()),
                messages: vec![message],
            });
        }
    }

    /// Shows the file as an own message and asks for an upload slot. A
    /// voice message comes with how long it lasts and its waveform, which
    /// only the own message shows.
    async fn send_file(
        &mut self,
        to: BareJid,
        path: PathBuf,
        voice: Option<(u64, Vec<u16>)>,
    ) -> Result<()> {
        self.require_encryption_state()?;
        let file = LocalFile::read(&path)?;
        let service = self
            .upload
            .clone()
            .ok_or_else(|| anyhow!("your server does not offer file upload (XEP-0363)"))?;
        let encrypt = self.encryption_enabled(&to);
        // AES-GCM adds its 16-byte tag.
        let upload_size = if encrypt { file.size + 16 } else { file.size };
        if let Some(max) = service.max_size
            && upload_size > max
        {
            anyhow::bail!(
                "{} is {}; your server accepts files up to {}",
                file.name,
                format_size(file.size),
                format_size(max)
            );
        }
        let group = self.rooms.contains_key(&to);
        let id = self.next_id("msg");
        let own_sender = self.own_sender(&to);
        let mut echo = Message::text(id.clone(), own_sender, "", now_ms());
        echo.own = true;
        echo.state = MessageState::Sending;
        echo.encrypted = encrypt;
        let voice_message = voice.is_some();
        let (duration_ms, waveform) = voice.unzip();
        echo.attachment = Some(Attachment {
            kind: file.kind,
            name: file.name.clone(),
            mime: Some(file.mime.clone()),
            size: Some(file.size),
            dimensions: file.dimensions,
            duration_ms,
            waveform: waveform.unwrap_or_default(),
            voice: voice_message,
            sticker: false,
        });
        if let Some(room) = self.rooms.get(&to) {
            echo.sender_name = room.nick.clone();
        }
        self.touch_conversation(&to, group, &echo, false);
        self.apply(Parsed {
            conversation: to.clone(),
            group,
            message: echo,
            action: Action::New,
            stanza_id: Some(id.clone()),
            room_id: None,
            archive_id: None,
            occupant_id: None,
            reply: None,
            media_url: None,
        });
        self.uploads.insert(id.clone(), path);
        let iq_id = self.next_id("slot");
        // An encrypted upload gets a random name that keeps only the
        // extension, which receivers go by to show it (as Conversations does).
        let request = if encrypt {
            let mut random = [0u8; 12];
            getrandom::fill(&mut random).map_err(|e| anyhow!("no random source: {e}"))?;
            let stem: String = random.iter().map(|b| format!("{b:02x}")).collect();
            let extension = std::path::Path::new(&file.name)
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| e.chars().all(|c| c.is_ascii_alphanumeric()) && e.len() <= 8)
                .map(str::to_ascii_lowercase)
                .unwrap_or_else(|| "bin".to_owned());
            SlotRequest {
                filename: format!("{stem}.{extension}"),
                size: upload_size,
                content_type: Some(ENCRYPTED_MIME.to_owned()),
            }
        } else {
            SlotRequest {
                filename: file.name.clone(),
                size: file.size,
                content_type: Some(file.mime.clone()),
            }
        };
        self.slots.insert(
            iq_id.clone(),
            PendingUpload {
                conversation: to,
                id,
                file,
                encrypt,
            },
        );
        self.send(Iq::from_get(iq_id, request).with_to(service.jid).into())
            .await
    }

    /// Loads an attachment for the UI: an own upload from its file, others
    /// from their URL. Previews from people not in the roster wait for the
    /// user to ask, since loading one tells the file's host our address.
    fn fetch_media(
        &self,
        conversation: ConversationId,
        message_id: String,
        thumbnail: bool,
    ) -> Result<()> {
        let source = self.media_source(&conversation, &message_id)?;
        if thumbnail && let MediaSource::Url(_) = source {
            let jid = BareJid::new(&conversation.0)?;
            let trusted = self.rooms.contains_key(&jid)
                || self.roster.contains_key(&jid) && self.subscriptions.contains_key(&jid);
            if !trusted {
                self.ctx.events.send(BackendEvent::Media {
                    conversation,
                    message_id,
                    thumbnail,
                    whole: false,
                    result: Err(
                        "Not loaded automatically from someone outside your contacts".to_owned(),
                    ),
                });
                return Ok(());
            }
        }
        let http = self.http.clone();
        let events = self.ctx.events.clone();
        anemo_core::rt::spawn(async move {
            let result = match source {
                MediaSource::Local(path) => {
                    anemo_core::rt::spawn_blocking(move || anemo_core::fs::read(path))
                        .await
                        .map_err(Into::into)
                }
                MediaSource::Url(url) => {
                    media::download(&http, &url, thumbnail.then_some(PREVIEW_LIMIT)).await
                }
            };
            // XMPP files have no thumbnails: a preview is the whole file.
            events.send(BackendEvent::Media {
                conversation,
                message_id,
                thumbnail,
                whole: true,
                result: result.map(Arc::new).map_err(|e| format!("{e:#}")),
            });
        });
        Ok(())
    }

    fn save_media(&self, conversation: ConversationId, message_id: String, path: PathBuf) {
        let source = self.media_source(&conversation, &message_id);
        let http = self.http.clone();
        let events = self.ctx.events.clone();
        anemo_core::rt::spawn(async move {
            let saved = async {
                match source? {
                    MediaSource::Local(from) => {
                        anemo_core::media::save_attachment(&path, move |file| {
                            let mut source = anemo_core::fs::open(from)?;
                            std::io::copy(&mut source, file)?;
                            Ok(())
                        })
                        .await?;
                    }
                    MediaSource::Url(url) => {
                        let bytes = media::download(&http, &url, None).await?;
                        anemo_core::media::save_attachment(&path, move |file| {
                            std::io::Write::write_all(file, &bytes)
                        })
                        .await?;
                    }
                }
                anyhow::Ok(())
            };
            match saved.await {
                Ok(()) => events.send(BackendEvent::Saved(path)),
                Err(e) => events.send(BackendEvent::SaveFailed {
                    path,
                    error: format!("Could not save the file: {e:#}"),
                }),
            }
        });
    }

    /// Sends a copy of a message to another conversation: its text again,
    /// or its file uploaded again. A file is downloaded first (and
    /// decrypted, if it came encrypted), so the copy is encrypted for the
    /// conversation it goes to, and an encrypted file's key never goes out
    /// where the original was not encrypted.
    async fn forward(
        &mut self,
        from: ConversationId,
        message_id: String,
        to: BareJid,
    ) -> Result<()> {
        let jid = BareJid::new(&from.0)?;
        let message = self
            .timelines
            .get(&jid, &message_id)
            .cloned()
            .ok_or_else(|| anyhow!("that message is no longer loaded"))?;
        if matches!(
            message.kind,
            MessageKind::Redacted | MessageKind::Undecryptable | MessageKind::Unsupported
        ) {
            anyhow::bail!("that message cannot be forwarded");
        }
        let Some(attachment) = message.attachment else {
            let body = match message.kind {
                MessageKind::Emote => format!("/me {}", message.body),
                _ => message.body,
            };
            return self.send_text(to, body, None).await;
        };
        let url = match self.media_source(&from, &message_id)? {
            MediaSource::Local(path) => return self.send_file(to, path, None).await,
            MediaSource::Url(url) => url,
        };
        // Kept with the account, as the copy's own upload is shown from it.
        let name = std::path::Path::new(&attachment.name)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("file")
            .to_owned();
        let dir = self
            .ctx
            .storage
            .account_dir(&self.ctx.account)?
            .join("forwarded")
            .join(self.next_id("fwd"));
        let http = self.http.clone();
        let internal = self.internal_tx.clone();
        let events = self.ctx.events.clone();
        anemo_core::rt::spawn(async move {
            let downloaded = async {
                let bytes = media::download(&http, &url, None).await?;
                let path = dir.join(&name);
                anemo_core::fs::create_dir_all(&dir)?;
                anemo_core::fs::write(&path, bytes)?;
                anyhow::Ok(path)
            };
            match downloaded.await {
                Ok(path) => {
                    let _ = internal.send(Internal::Forward { to, path });
                }
                Err(e) => {
                    events.error(format!("Could not forward {name}: {e:#}"));
                }
            }
        });
        Ok(())
    }

    fn media_source(&self, conversation: &ConversationId, message_id: &str) -> Result<MediaSource> {
        if let Some(path) = self.uploads.get(message_id) {
            return Ok(MediaSource::Local(path.clone()));
        }
        let jid = BareJid::new(&conversation.0)?;
        self.timelines
            .media_url(&jid, message_id)
            .map(MediaSource::Url)
            .ok_or_else(|| anyhow!("that message has no attachment"))
    }

    fn set_roster(&mut self, roster: Roster, full: bool) {
        for item in roster.items {
            if item.subscription == Subscription::Remove {
                self.roster.remove(&item.jid);
                self.subscriptions.remove(&item.jid);
                self.roster_groups.remove(&item.jid);
                self.asking.remove(&item.jid);
                self.ctx
                    .events
                    .send(BackendEvent::ConversationRemoved(ConversationId(
                        item.jid.to_string(),
                    )));
                continue;
            }
            let name = item.name.clone().unwrap_or_else(|| item.jid.to_string());
            self.subscriptions
                .insert(item.jid.clone(), item.subscription.clone());
            self.roster_groups
                .insert(item.jid.clone(), item.groups.clone());
            if item.ask == Ask::Subscribe {
                self.asking.insert(item.jid.clone());
            } else {
                self.asking.remove(&item.jid);
            }
            let fresh = self.direct_conversation(&item.jid, &name);
            let entry = self.roster.entry(item.jid.clone()).or_insert(fresh.clone());
            entry.name = name;
            entry.presence = fresh.presence;
            entry.encrypted = fresh.encrypted;
            entry.contact = fresh.contact;
            entry.contact_request = fresh.contact_request;
            entry.avatar = fresh.avatar;
            if !full {
                self.ctx
                    .events
                    .send(BackendEvent::ConversationUpserted(entry.clone()));
            }
            self.send_details(&item.jid);
        }
        if full {
            self.publish_conversations();
        }
    }

    fn publish_conversations(&self) {
        let mut list: Vec<Conversation> = self.roster.values().cloned().collect();
        list.extend(self.room_conversations());
        self.ctx.events.send(BackendEvent::ConversationsReset(list));
    }

    async fn on_presence(&mut self, presence: Presence) -> Result<()> {
        let Some(from) = presence.from.clone() else {
            return Ok(());
        };
        let bare = from.to_bare();
        if self.rooms.contains_key(&bare) {
            return self.on_room_presence(from, bare, presence).await;
        }
        if presence.type_ == PresenceType::None {
            self.on_vcard_update(&bare, &presence);
        }
        if bare == self.own {
            return Ok(());
        }
        match presence.type_ {
            PresenceType::Subscribe => return self.on_contact_request(bare).await,
            // They withdrew a request the user has not answered.
            PresenceType::Unsubscribe => {
                if self.requests.remove(&bare) {
                    self.update_contact(&bare);
                }
                return Ok(());
            }
            _ => {}
        }
        let resource = from.resource().map(|r| r.to_string());
        let resources = self.resources.entry(bare.clone()).or_default();
        let statuses = self.statuses.entry(bare.clone()).or_default();
        let status = presence::status_of(&presence);
        match (presence.type_, resource) {
            (PresenceType::None, Some(resource)) => {
                resources.insert(resource.clone(), availability(presence.show.as_ref()));
                match status {
                    Some(status) => statuses.insert(resource, status),
                    None => statuses.remove(&resource),
                };
            }
            (PresenceType::Unavailable, Some(resource)) => {
                resources.remove(&resource);
                statuses.remove(&resource);
            }
            // Unavailable from the bare JID: every resource is gone.
            (PresenceType::Unavailable, None) => {
                resources.clear();
                statuses.clear();
            }
            // Subscription answers change the roster, which the server
            // pushes.
            _ => return Ok(()),
        }
        if resources.is_empty() {
            // Nobody left to finish typing.
            let name = self.contact_name(&bare);
            self.set_typing(&bare, name, false);
        }
        self.update_contact(&bare);
        Ok(())
    }

    /// Someone asked to see our presence (RFC 6121 §3.1.3).
    async fn on_contact_request(&mut self, jid: BareJid) -> Result<()> {
        // Someone the user added, or asked to add, is expected to ask back,
        // and one who sees our presence already has the user's consent.
        if self.contact_status(&jid) != ContactStatus::NotAdded || self.shares_presence(&jid) {
            return self.send(Presence::subscribed().with_to(jid).into()).await;
        }
        let new = self.requests.insert(jid.clone());
        if self.roster.contains_key(&jid) {
            self.update_contact(&jid);
        } else {
            let conversation = self.direct_conversation(&jid, jid.as_str());
            self.roster.insert(jid.clone(), conversation.clone());
            self.ctx
                .events
                .send(BackendEvent::ConversationUpserted(conversation));
        }
        if new {
            self.notify_contact_request(&jid);
        }
        Ok(())
    }

    /// Adds a contact to the roster and asks to see their presence.
    async fn add_contact(&mut self, address: &str) -> Result<()> {
        // A room's occupant, from its members list: a private chat.
        if let Ok(occupant) = FullJid::new(address.trim())
            && self.rooms.contains_key(&occupant.to_bare())
        {
            return self.open_private_chat(&occupant);
        }
        let jid = BareJid::new(address.trim())
            .ok()
            .filter(|jid| jid.node().is_some())
            .ok_or_else(|| anyhow!("enter an address like friend@example.org"))?;
        if jid == self.own {
            anyhow::bail!("that is your own address");
        }
        if self.rooms.contains_key(&jid) {
            anyhow::bail!("{jid} is a room you joined");
        }
        if !self.subscriptions.contains_key(&jid) {
            // Into the roster first, so the contact shows before they
            // answer. (A roster set replaces an item, name included, so
            // only for new ones.)
            let item = RosterItem {
                jid: jid.clone(),
                name: None,
                subscription: Subscription::None,
                ask: Ask::None,
                groups: vec![],
                approved: None,
            };
            let id = self.next_id("roster-add");
            let roster = Roster {
                ver: None,
                items: vec![item],
            };
            self.send(Iq::from_set(id, roster).into()).await?;
        }
        // Adding someone who asked to add the user accepts them too.
        if self.requests.remove(&jid) {
            self.send(Presence::subscribed().with_to(jid.clone()).into())
                .await?;
        }
        if self.contact_status(&jid) == ContactStatus::NotAdded {
            self.send(Presence::subscribe().with_to(jid.clone()).into())
                .await?;
        }
        self.update_contact(&jid);
        self.ctx
            .events
            .send(BackendEvent::ConversationReady(ConversationId(
                jid.to_string(),
            )));
        Ok(())
    }

    async fn answer_contact_request(&mut self, jid: BareJid, accept: bool) -> Result<()> {
        self.requests.remove(&jid);
        if accept {
            self.send(Presence::subscribed().with_to(jid.clone()).into())
                .await?;
            // Add them back, as they presumably expect.
            if self.contact_status(&jid) == ContactStatus::NotAdded {
                self.send(Presence::subscribe().with_to(jid.clone()).into())
                    .await?;
            }
        } else {
            let decline = Presence::new(PresenceType::Unsubscribed).with_to(jid.clone());
            self.send(decline.into()).await?;
        }
        self.update_contact(&jid);
        Ok(())
    }

    async fn handle_command(&mut self, command: BackendCommand) -> Result<()> {
        match command {
            // An invitation has nothing to show until it is accepted.
            BackendCommand::OpenConversation(id) if self.is_invitation(&BareJid::new(&id.0)?) => {
                self.ctx.events.send(BackendEvent::TimelineReset {
                    conversation: id.clone(),
                    messages: Vec::new(),
                });
                self.ctx.events.send(BackendEvent::HistoryExhausted(id));
            }
            BackendCommand::LoadOlder(id)
            | BackendCommand::MarkRead(id)
            | BackendCommand::MarkNotificationRead {
                conversation: id, ..
            } if self.is_invitation(&BareJid::new(&id.0)?) => {}
            BackendCommand::OpenConversation(id) => {
                let jid = BareJid::new(&id.0)?;
                self.open.insert(jid.clone());
                if let Some(room) = self.rooms.get_mut(&jid) {
                    room.unread = 0;
                    room.mentions = 0;
                }
                if let Some(c) = self.roster.get_mut(&jid) {
                    c.unread = 0;
                }
                let history = self.history.entry(jid.clone()).or_default();
                if history.oldest.is_none() && !history.complete && !history.in_flight {
                    self.query_archive(jid.clone()).await?;
                }
                self.conversation_opened(&jid).await?;
                self.send_details(&jid);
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
            // Rooms see mentions by the nickname in the text.
            BackendCommand::SendText {
                conversation,
                body,
                reply_to,
                mentions: _,
                thread: _,
            } => {
                self.send_text(BareJid::new(&conversation.0)?, body, reply_to)
                    .await?;
            }
            BackendCommand::ToggleReaction {
                conversation,
                message_id,
                key,
            } => {
                self.toggle_reaction(BareJid::new(&conversation.0)?, message_id, key)
                    .await?
            }
            BackendCommand::SendFile {
                conversation, path, ..
            } => {
                self.send_file(BareJid::new(&conversation.0)?, path, None)
                    .await?
            }
            // XMPP has no voice messages of its own: Conversations and the
            // like send a recording as an audio file, and show it with a
            // player.
            BackendCommand::SendVoice {
                conversation,
                path,
                duration_ms,
                waveform,
                ..
            } => {
                self.send_file(
                    BareJid::new(&conversation.0)?,
                    path,
                    Some((duration_ms, waveform)),
                )
                .await?
            }
            BackendCommand::FetchMedia {
                conversation,
                message_id,
                thumbnail,
            } => self.fetch_media(conversation, message_id, thumbnail)?,
            BackendCommand::SaveMedia {
                conversation,
                message_id,
                path,
            } => self.save_media(conversation, message_id, path),
            BackendCommand::EditMessage {
                conversation,
                message_id,
                body,
            } => {
                self.edit_message(BareJid::new(&conversation.0)?, message_id, body)
                    .await?
            }
            BackendCommand::DeleteMessage {
                conversation,
                message_id,
            } => {
                self.delete_message(BareJid::new(&conversation.0)?, message_id)
                    .await?
            }
            BackendCommand::Forward {
                conversation,
                message_id,
                to,
            } => {
                self.forward(conversation, message_id, BareJid::new(&to.0)?)
                    .await?
            }
            BackendCommand::SetTyping {
                conversation,
                typing,
            } => {
                self.set_own_typing(BareJid::new(&conversation.0)?, typing)
                    .await?
            }
            BackendCommand::MarkRead(id) => {
                let jid = BareJid::new(&id.0)?;
                if !self.answers.roster_ready && self.unmarked.contains_key(&jid) {
                    self.answer_notification(jid, None).await?;
                } else {
                    self.mark_read(jid).await?;
                }
            }
            BackendCommand::MarkNotificationRead { conversation, .. } => {
                self.answer_notification(BareJid::new(&conversation.0)?, None)
                    .await?;
            }
            // XMPP has no threads: the reply goes to the conversation.
            BackendCommand::ReplyToNotification {
                conversation,
                thread: _,
                body,
            } => {
                let jid = BareJid::new(&conversation.0)?;
                self.answer_notification(jid, Some(body)).await?;
            }
            BackendCommand::AddContact(address) => self.add_contact(&address).await?,
            BackendCommand::CreateRoom {
                name,
                private,
                invite,
            } => self.create_room(&name, private, &invite).await?,
            BackendCommand::Invite {
                conversation,
                address,
            } => {
                let room = BareJid::new(&conversation.0)?;
                self.invite_to_room(&room, &address).await?
            }
            BackendCommand::Rename { conversation, name } => {
                self.rename(&BareJid::new(&conversation.0)?, &name).await?
            }
            BackendCommand::SetNickname {
                conversation,
                nickname,
            } => {
                self.set_nickname(BareJid::new(&conversation.0)?, nickname)
                    .await?
            }
            BackendCommand::SetTopic {
                conversation,
                topic,
            } => {
                self.set_subject(&BareJid::new(&conversation.0)?, &topic)
                    .await?
            }
            BackendCommand::RemoveContact(conversation) => {
                self.remove_contact(&BareJid::new(&conversation.0)?).await?
            }
            BackendCommand::FindMembers {
                conversation,
                query,
            } => {
                self.find_members(conversation, query);
            }
            BackendCommand::ListMembers(conversation) => {
                self.list_members(conversation.clone());
                self.fetch_banned(&BareJid::new(&conversation.0)?).await?;
            }
            BackendCommand::AnswerContactRequest {
                conversation,
                accept,
            } => {
                self.answer_contact_request(BareJid::new(&conversation.0)?, accept)
                    .await?
            }
            BackendCommand::Join(target) => {
                let room = BareJid::new(target.trim())
                    .map_err(|_| anyhow!("not a room address: {target}"))?;
                if room.node().is_none() {
                    anyhow::bail!("not a room address: {target}");
                }
                self.join_room(room, None, true).await?;
            }
            BackendCommand::LeaveConversation(id) => {
                let room = BareJid::new(&id.0)?;
                if self.is_invitation(&room) {
                    return self.answer_invitation(room, false).await;
                }
                self.require_room(&room)?;
                self.leave_room(room).await?;
            }
            BackendCommand::SetNotify {
                conversation,
                level,
            } => self.set_notify(&conversation, level)?,
            BackendCommand::SetEncryption {
                conversation,
                enabled,
            } => {
                self.set_encryption(BareJid::new(&conversation.0)?, enabled)
                    .await?
            }
            BackendCommand::SetKeyTrust {
                conversation,
                owner,
                device,
                trust,
            } => self.set_key_trust(BareJid::new(&conversation.0)?, &owner, &device, trust)?,
            // Matrix verification and recovery; OMEMO trust is per device.
            BackendCommand::Recover(_)
            | BackendCommand::EnableRecovery
            | BackendCommand::ResetRecovery { .. }
            | BackendCommand::StartVerification
            | BackendCommand::VerifyWithEmojis
            | BackendCommand::GrantLogin(_)
            | BackendCommand::ScannedQr(_)
            | BackendCommand::AcceptVerification
            | BackendCommand::ConfirmVerification(_)
            | BackendCommand::CancelVerification
            | BackendCommand::VerifyUser(_)
            | BackendCommand::WithdrawVerification(_)
            | BackendCommand::AcceptIdentity(_) => {}
            // No threads here (see `Features`).
            BackendCommand::CloseThreadList(_)
            | BackendCommand::ListThreads { .. }
            | BackendCommand::OpenThread { .. }
            | BackendCommand::CloseThread(_)
            | BackendCommand::LoadOlderInThread(_) => {}
            BackendCommand::AnswerInvite {
                conversation,
                accept,
            } => {
                self.answer_invitation(BareJid::new(&conversation.0)?, accept)
                    .await?
            }
            BackendCommand::SetPush(endpoint) => self.set_push(endpoint).await,
            BackendCommand::FetchAvatar(key) => self.fetch_avatar(key).await?,
            BackendCommand::Search {
                conversation,
                query,
            } => self.search(BareJid::new(&conversation.0)?, query).await?,
            BackendCommand::FetchLinkPreview {
                conversation,
                url,
                asked,
            } => {
                // This device loads the page, which tells the site the
                // user's address: only when the user asks.
                if !asked {
                    self.ctx.events.send(BackendEvent::LinkPreview {
                        conversation,
                        url,
                        result: anemo_core::LinkPreviewResult::AskFirst,
                    });
                    return Ok(());
                }
                let http = self.http.clone();
                let events = self.ctx.events.clone();
                anemo_core::rt::spawn(async move {
                    let result = preview::fetch(&http, &url).await;
                    events.send(BackendEvent::LinkPreview {
                        conversation,
                        url,
                        result,
                    });
                });
            }
            BackendCommand::SetIgnored { user, ignored } => {
                self.set_blocked(&user, ignored).await?
            }
            BackendCommand::Report { target, reason } => self.report(target, &reason).await?,
            BackendCommand::ChangePassword { current, new } => {
                self.change_password(&current, &new).await?
            }
            BackendCommand::DeleteAccount { password } => self.delete_account(&password).await?,
            BackendCommand::SetOwnAvatar(path) => self.set_own_avatar(path).await?,
            BackendCommand::SetRoomAvatar { conversation, path } => {
                self.publish_room_avatar(&conversation, path).await?
            }
            // Matrix polls and spaces.
            BackendCommand::VotePoll { .. }
            | BackendCommand::EndPoll { .. }
            | BackendCommand::ListSpaceRooms { .. } => {}
            // Matrix account and room management, which the UI offers only
            // for Matrix accounts.
            BackendCommand::SetPresence(own) => self.set_presence(own).await?,
            BackendCommand::SetDisplayName(_)
            | BackendCommand::ListDevices
            | BackendCommand::RenameDevice { .. }
            | BackendCommand::SignOutDevices { .. }
            | BackendCommand::SetPrivateReceipts(_)
            | BackendCommand::SetMarkedUnread { .. }
            | BackendCommand::SetTag { .. }
            | BackendCommand::SetPinned { .. }
            | BackendCommand::SearchUsers(_)
            | BackendCommand::ListMutualRooms(_)
            | BackendCommand::ListImagePacks(_)
            | BackendCommand::FetchImage(_)
            | BackendCommand::SendSticker { .. }
            | BackendCommand::SetJoinRule { .. }
            | BackendCommand::SetHistoryVisibility { .. }
            | BackendCommand::SetPublished { .. }
            | BackendCommand::AddAlias { .. }
            | BackendCommand::RemoveAlias { .. }
            | BackendCommand::SetMainAlias { .. }
            | BackendCommand::UpgradeRoom(_)
            | BackendCommand::OpenSuccessor(_) => {}
            BackendCommand::ListPublicRooms {
                server,
                query,
                more,
            } => self.list_public_rooms(server, query, more).await?,
            BackendCommand::Kick {
                conversation,
                user,
                reason,
            } => self.kick(conversation, user, reason).await?,
            BackendCommand::Ban {
                conversation,
                user,
                reason,
            } => self.ban(conversation, user, reason).await?,
            BackendCommand::Unban { conversation, user } => self.unban(conversation, user).await?,
            BackendCommand::SetPowerLevel {
                conversation,
                user,
                level,
            } => self.set_rank(conversation, user, level).await?,
            BackendCommand::SetInForeground(foreground) => {
                self.in_background = !foreground;
                // The tokio-xmpp stream tells the server again on every new
                // stream, where the server supports it.
                self.client.set_inactive(!foreground);
            }
            BackendCommand::Pushed(_) => {
                self.push.woken = true;
                // Run for a push: what is not urgent may wait.
                self.client.set_inactive(true);
            }
            BackendCommand::Logout | BackendCommand::Shutdown => unreachable!(),
        }
        Ok(())
    }

    /// Marks the conversation read, here and, through a displayed marker,
    /// for the contact's clients.
    async fn mark_read(&mut self, jid: BareJid) -> Result<()> {
        if let Some(room) = self.rooms.get_mut(&jid) {
            room.unread = 0;
            room.mentions = 0;
            self.update_room(&jid);
        }
        if let Some(c) = self.roster.get_mut(&jid) {
            c.unread = 0;
            self.ctx
                .events
                .send(BackendEvent::ConversationUpserted(c.clone()));
        }
        if let Some(id) = self.unmarked.get(&jid).cloned()
            && self.shares_presence(&jid)
        {
            // To the bare JID, so every client of the contact sees it.
            let marker = XmppMessage::chat(Some(Jid::from(jid.clone())))
                .with_payloads(vec![Displayed { id: MessageId(id) }.into(), hint("store")]);
            self.send(marker.into()).await?;
        }
        self.unmarked.remove(&jid);
        self.forget_answer(&jid);
        self.publish_displayed(&jid).await
    }

    async fn send_text(
        &mut self,
        to: BareJid,
        body: String,
        reply_to: Option<String>,
    ) -> Result<()> {
        self.require_encryption_state()?;
        let group = self.rooms.contains_key(&to);
        // A reply names its original and quotes it for clients without
        // XEP-0461, marking the quote as fallback (XEP-0428).
        let reply = match reply_to {
            Some(original) => {
                let target = self.reference(&to, &original)?;
                let quoted = self
                    .timelines
                    .get(&to, &original)
                    .cloned()
                    .ok_or_else(|| anyhow!("that message is no longer loaded"))?;
                Some((target, quoted))
            }
            None => None,
        };
        let (id, mut stanza) = self.stanza_to(&to);
        let mut wire_body = body.clone();
        if let Some((target, quoted)) = &reply {
            let quote = quote_fallback(&quoted.preview());
            let end = quote.chars().count();
            wire_body = format!("{quote}{body}");
            stanza.payloads.push(
                Element::builder("reply", NS_REPLY)
                    .attr(xml_ncname!("to").into(), quoted.sender_id.as_str())
                    .attr(xml_ncname!("id").into(), target.as_str())
                    .build(),
            );
            stanza.payloads.push(
                Element::builder("fallback", NS_FALLBACK)
                    .attr(xml_ncname!("for").into(), NS_REPLY)
                    .append(
                        Element::builder("body", NS_FALLBACK)
                            .attr(xml_ncname!("start").into(), "0")
                            .attr(xml_ncname!("end").into(), end.to_string())
                            .build(),
                    )
                    .build(),
            );
        }
        let encrypted = self.encryption_enabled(&to);
        if !encrypted {
            stanza.bodies.insert(Lang(String::new()), wire_body.clone());
        }
        stanza.payloads.push(ChatState::Active.into());
        self.sent_states.insert(to.clone(), ChatState::Active);
        if !group {
            stanza.payloads.push(receipts::Request.into());
            stanza.payloads.push(Markable.into());
        }

        let own_sender = self.own_sender(&to);
        let (kind, body) = parse::text_kind(body);
        let mut echo = Message::text(id.clone(), own_sender.as_str(), body, now_ms());
        echo.kind = kind;
        echo.own = true;
        echo.state = MessageState::Sending;
        echo.encrypted = encrypted;
        if group {
            echo.sender_name = self.rooms[&to].nick.clone();
        }
        self.touch_conversation(&to, group, &echo, false);
        self.apply(Parsed {
            conversation: to.clone(),
            group,
            message: echo,
            action: Action::New,
            stanza_id: Some(id.clone()),
            room_id: None,
            archive_id: None,
            occupant_id: None,
            reply: reply.map(|(target, quoted)| ReplyRef {
                id: target,
                quote: Some(quoted.preview()),
            }),
            media_url: None,
        });
        if encrypted {
            return self
                .queue_encrypted(QueuedSend {
                    to,
                    id,
                    stanza,
                    body: wire_body,
                    deadline: Self::key_deadline(),
                })
                .await;
        }

        let sent =
            anemo_core::rt::time::timeout(SEND_TIMEOUT, self.client.send_stanza(stanza.into()))
                .await;
        let state = match sent {
            Ok(Ok(_)) => {
                self.pending.insert(id.clone(), to.clone());
                // Group messages stay "sending" until the room reflects them.
                if group {
                    return Ok(());
                }
                MessageState::Sent
            }
            Ok(Err(_)) | Err(_) => MessageState::Failed,
        };
        if let Some(echo) = self.timelines.set_state(&to, &id, state, &own_sender) {
            self.ctx.events.send(BackendEvent::MessagesUpserted {
                conversation: ConversationId(to.to_string()),
                messages: vec![echo],
            });
        }
        Ok(())
    }

    /// Sends "composing" or "paused" (XEP-0085) when it changes. Contacts
    /// that cannot see our presence and rooms not joined get nothing, and
    /// "paused" only follows "composing".
    async fn set_own_typing(&mut self, to: BareJid, typing: bool) -> Result<()> {
        let group = match self.rooms.get(&to) {
            Some(room) if room.joined => true,
            Some(_) => return Ok(()),
            None if self.shares_presence(&to) => false,
            None => return Ok(()),
        };
        let previous = self.sent_states.get(&to).cloned();
        let state = if typing {
            ChatState::Composing
        } else if previous == Some(ChatState::Composing) {
            ChatState::Paused
        } else {
            return Ok(());
        };
        if previous.as_ref() == Some(&state) {
            return Ok(());
        }
        self.sent_states.insert(to.clone(), state.clone());
        let stanza = if group {
            XmppMessage::groupchat(Some(Jid::from(to)))
        } else {
            XmppMessage::chat(Some(self.address(&to)))
        };
        let stanza = stanza.with_payloads(vec![state.into(), hint("no-store")]);
        self.send(stanza.into()).await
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
            vec![Field::text_single(
                "with",
                &self.address(&conversation).to_string(),
            )]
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

    async fn logout(self) {
        // A closed account's stream is gone already, and a clean close
        // would wait for reconnections that cannot sign in.
        if !self.account.removed {
            self.client.send_end().await;
        }
        if let Err(e) = self.ctx.storage.remove_account(&self.ctx.account) {
            log::error!("removing account data: {e:#}");
        }
        self.ctx.events.send(BackendEvent::LoggedOut);
    }

    async fn send(&mut self, stanza: Stanza) -> Result<()> {
        anemo_core::rt::time::timeout(SEND_TIMEOUT, self.client.send_stanza(stanza))
            .await
            .map_err(|_| anyhow!("timed out sending to server"))??;
        Ok(())
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("anemo-{prefix}-{:x}-{}", now_ms(), self.counter)
    }
}

/// What to tell the user when the server ended the stream with an error.
fn stream_error_reason(error: &tokio_xmpp::Error) -> Option<String> {
    let tokio_xmpp::Error::StreamError(error) = error else {
        return None;
    };
    let error = &error.0;
    // The stream stays down: reconnecting would push the other connection
    // off in turn (see the patched tokio-xmpp).
    if error.condition == tokio_xmpp::parsers::stream_error::DefinedCondition::Conflict {
        return Some(
            "another connection took over this session, perhaps Anemo running \
             elsewhere with the same data; restart Anemo to connect again"
                .into(),
        );
    }
    let text = error
        .get_best_text(vec!["en"])
        .map_or_else(|| error.condition.to_string(), |(_, text)| text.clone());
    Some(format!(
        "the server closed the connection ({text}); reconnecting"
    ))
}

fn connect(
    own: &BareJid,
    resource: &str,
    server: &str,
    password: &str,
    saved: Option<connection::SavedStream>,
) -> Result<(Connection, mpsc::UnboundedReceiver<Attempt>)> {
    set_tls_config();
    let (connector, attempts) = ReportingConnector::new(server)?;
    let jid = own.with_resource_str(resource)?;
    let client = Connection::new(jid.into(), password.to_owned(), connector, saved);
    Ok((client, attempts))
}

/// Sets what XMPP connections trust. The browser makes its own connections, and checks them itself.
#[cfg(target_family = "wasm")]
fn set_tls_config() {}

/// Sets what XMPP connections trust, as reqwest does for HTTP: the
/// certificate authorities the platform gives, where it gives them
/// (Android), or else the platform's verifier. Once per process.
#[cfg(not(target_family = "wasm"))]
fn set_tls_config() {
    use tokio_xmpp::rustls::{ClientConfig, RootCertStore, pki_types::CertificateDer};
    static SET: std::sync::Once = std::sync::Once::new();
    SET.call_once(|| {
        let config = match anemo_core::tls::trusted_certificates() {
            Some(trusted) => {
                let mut roots = RootCertStore::empty();
                let (_, unusable) = roots.add_parsable_certificates(
                    trusted
                        .iter()
                        .map(|der| CertificateDer::from(der.as_slice())),
                );
                if unusable > 0 {
                    log::info!("{unusable} trusted certificates are unusable");
                }
                ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth()
            }
            #[cfg(not(target_os = "android"))]
            None => {
                use rustls_platform_verifier::ConfigVerifierExt as _;
                match ClientConfig::with_platform_verifier() {
                    Ok(config) => config,
                    Err(e) => {
                        log::error!("no platform certificate verifier: {e}");
                        return;
                    }
                }
            }
            // Its verifier needs Java set up that Anemo leaves out.
            #[cfg(target_os = "android")]
            None => {
                log::error!("no trusted certificates were given");
                return;
            }
        };
        tokio_xmpp::connect::tls_common::set_client_config(Arc::new(config));
    });
}

/// A contact resource's availability from its presence `<show/>`.
fn availability(show: Option<&Show>) -> Availability {
    match show {
        None | Some(Show::Chat) => Availability::Online,
        Some(Show::Dnd) => Availability::Busy,
        Some(Show::Away | Show::Xa) => Availability::Away,
    }
}

/// The quote in front of a reply's body for clients without XEP-0461:
/// each line of the original prefixed with `> `.
fn quote_fallback(original: &str) -> String {
    let mut quote: String = original.lines().map(|line| format!("> {line}\n")).collect();
    if quote.is_empty() {
        quote.push_str(">\n");
    }
    quote
}

/// A Message Processing Hint (XEP-0334) such as `store` or `no-store`.
/// An IQ get with any payload, to the account's server unless `to`.
/// What an error says, for the user.
pub(crate) fn reason(error: &StanzaError) -> String {
    error
        .texts
        .values()
        .next()
        .cloned()
        .unwrap_or_else(|| format!("{:?}", error.defined_condition))
}

fn iq_get(id: String, to: Option<Jid>, payload: Element) -> Iq {
    Iq::Get {
        from: None,
        to,
        id,
        payload,
    }
}

/// An IQ set with any payload, to the account's server unless `to`.
fn iq_set(id: String, to: Option<Jid>, payload: Element) -> Iq {
    Iq::Set {
        from: None,
        to,
        id,
        payload,
    }
}

fn hint(name: &str) -> Element {
    Element::builder(name, NS_HINTS).build()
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
        identities: vec![Identity::new("client", client_type, "en", "Anemo")],
        features: [
            ns::DISCO_INFO,
            ns::PING,
            ns::MUC,
            ns::CARBONS,
            ns::MAM,
            ns::SID,
            ns::CHATSTATES,
            ns::RECEIPTS,
            ns::DISPLAYED_MARKERS,
            ns::OOB,
            NS_CORRECT,
            NS_RETRACT,
            NS_REACTIONS,
            NS_REPLY,
            omemo::DEVICE_LIST_NOTIFY,
            omemo::DEVICE_LIST_NOTIFY_2,
            muc::BOOKMARKS_NOTIFY,
            avatar::METADATA_NOTIFY,
            mds::NOTIFY,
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

    use anemo_core::{AccountId, LoginRequest, Protocol, StartMode, Storage, account_channels};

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
            browser: false,
            code: false,
            register: false,
            token: None,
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

    fn test_session() -> (
        tempfile::TempDir,
        Session,
        async_channel::Receiver<(AccountId, BackendEvent)>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let (tx, rx) = async_channel::unbounded();
        let account = AccountId::generate(Protocol::Xmpp);
        storage
            .save_account(StoredAccount {
                id: account.clone(),
                protocol: Protocol::Xmpp,
                user_id: "alice@example.org".into(),
                server: "127.0.0.1:1".into(),
            })
            .unwrap();
        storage
            .set_secret(&account, secret_keys::XMPP_PASSWORD, "dummy")
            .unwrap();
        let (_handle, ctx) = account_channels(account, StartMode::Restore, tx, storage);
        omemo::open(&ctx)
            .unwrap()
            .set_encryption("bo@example.org", true)
            .unwrap();
        (dir, Session::start(ctx).unwrap(), rx)
    }

    #[tokio::test]
    async fn saving_upload_over_source_preserves_contents() {
        let (dir, mut s, rx) = test_session();
        let p = dir.path().join("photo.jpg");
        std::fs::write(&p, b"original").unwrap();
        s.uploads.insert("m1".into(), p.clone());
        s.save_media(
            ConversationId("bo@example.org".into()),
            "m1".into(),
            p.clone(),
        );
        loop {
            match tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap()
                .1
            {
                BackendEvent::Saved(_) => break,
                BackendEvent::SaveFailed { error, .. } => panic!("{error}"),
                _ => {}
            }
        }
        assert_eq!(std::fs::read(&p).unwrap(), b"original");
    }

    #[tokio::test]
    async fn closed_room_counts_unread_messages() {
        let (_dir, mut s, rx) = test_session();
        let jid = BareJid::new("room@conference.example.org").unwrap();
        let mut room = Room::new("alice".into());
        room.joined = true;
        s.rooms.insert(jid.clone(), room);
        s.touch_conversation(
            &jid,
            true,
            &Message::text("m1", "room@conference.example.org/bo", "Hi", 1),
            true,
        );
        let mut unread = None;
        while let Ok((_, event)) = rx.try_recv() {
            if let BackendEvent::ConversationUpserted(c) = event {
                assert!(c.last_message.is_some());
                unread = Some(c.unread);
            }
        }
        assert_eq!(unread, Some(1));
        s.mark_read(jid.clone()).await.unwrap();
        assert_eq!(s.room_conversation(&jid).unread, 0);
    }

    #[tokio::test]
    async fn notification_reply_waits_for_encryption() {
        let (_dir, mut s, rx) = test_session();
        s.load_notify_levels();
        s.load_rooms();
        s.load_avatars();
        let peer = BareJid::new("bo@example.org").unwrap();
        let cmd = BackendCommand::ReplyToNotification {
            conversation: ConversationId(peer.to_string()),
            thread: None,
            body: "Hi".into(),
        };
        tokio::time::timeout(Duration::from_secs(1), s.handle_command(cmd))
            .await
            .unwrap()
            .unwrap();
        let mut states = vec![];
        while let Ok((_, event)) = rx.try_recv() {
            if let BackendEvent::MessagesUpserted { messages, .. } = event {
                for m in messages {
                    if m.body == "Hi" {
                        states.push(m.encrypted);
                    }
                }
            }
        }
        s.open_omemo();
        assert!(s.encryption_enabled(&peer));
        assert!(
            !states.contains(&false),
            "cold XMPP session queued unencrypted reply before restored OMEMO settings, states {states:?}"
        );
    }

    #[tokio::test]
    async fn missing_encryption_state_blocks_sending() {
        let (_dir, mut session, rx) = test_session();
        let peer = BareJid::new("bo@example.org").unwrap();
        let incoming = Message::text("m", peer.as_str(), "Hello", now_ms());
        session.notify_message(&peer, false, &incoming);
        session.answers.roster_ready = true;
        let error = session
            .answer_notification(peer, Some("reply".into()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("OMEMO"));
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok())
                .any(|(_, event)| matches!(event, BackendEvent::MessagesUpserted { .. }))
        );
    }

    #[tokio::test]
    async fn deleting_latest_message_updates_preview() {
        let (_dir, mut s, _rx) = test_session();
        let to = BareJid::new("bo@example.org").unwrap();
        let mut m = Message::text("msg-1", s.own_sender(&to), "old text", 1);
        m.own = true;
        s.touch_conversation(&to, false, &m, false);
        s.apply(Parsed {
            conversation: to.clone(),
            group: false,
            message: m,
            action: Action::New,
            stanza_id: Some("msg-1".into()),
            room_id: None,
            archive_id: None,
            occupant_id: None,
            reply: None,
            media_url: None,
        });
        s.apply_own(
            &to,
            Action::Retraction {
                target: "msg-1".into(),
            },
            String::new(),
        );
        assert_eq!(
            s.timelines.get(&to, "msg-1").unwrap().kind,
            anemo_core::MessageKind::Redacted
        );
        assert_ne!(
            s.roster[&to].last_message.as_deref(),
            Some("old text"),
            "sidebar still contains deleted message"
        );
    }
}
