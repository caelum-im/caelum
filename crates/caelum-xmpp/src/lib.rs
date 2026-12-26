// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! XMPP backend for Vireo, built on tokio-xmpp and xmpp-parsers.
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
mod calls;
mod catch_up;
mod commands;
mod connection;
mod connector;
mod contact_notify;
mod directory;
mod framing;
mod hibernate;
mod hostmeta;
mod index;
mod legacy_bookmarks;
mod manage;
mod mds;
mod media;
mod mention;
mod messages;
mod moderation;
mod muc;
mod nick;
mod notify;
mod notify_sync;
mod omemo;
mod own_vcard;
mod parse;
mod people;
mod pep;
mod pm;
mod presence;
mod preview;
mod push;
mod readers;
mod search;
mod serial;
mod sharing;
mod spoiler;
mod stickers;
mod threads;
mod timeline;
mod unknown_encryption;
mod voice;
mod websocket;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use web_time::Instant;

use anyhow::{Context as _, Result, anyhow};
use caelum_core::{AccountEvent, MediaEvent, RoomEvent, TimelineEvent, media::PREVIEW_LIMIT};
use caelum_core::{
    Attachment, AttachmentKind, BackendCommand, BackendContext, BackendEvent, ContactStatus,
    Conversation, ConversationId, ConversationKind, LocalFile, Member, Message, MessageKind,
    MessageState, NotificationQueue, NotifyLevel, Presence as Availability, Protocol, StartMode,
    StoredAccount, format_size, now_ms, secret_keys,
};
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
use tokio_xmpp::parsers::hashes::Algo;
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
use tokio_xmpp::parsers::sasl2::UserAgent;
use tokio_xmpp::parsers::stanza_error::{DefinedCondition, ErrorType, StanzaError};
use tokio_xmpp::parsers::stanza_id::OriginId;
use tokio_xmpp::parsers::stream_error::ReceivedStreamError;
use tokio_xmpp::{Event, FastToken, Sasl2, Stanza};

use crate::catch_up::CatchUp;
use crate::connection::Connection;
use crate::connector::{Attempt, ReportingConnector};
use crate::muc::{MucSession, Room};
use crate::omemo::{Incoming, OmemoSession, QueuedSend};
use crate::parse::{
    Action, Envelope, NS_FALLBACK, NS_REPLY, NS_RETRACT, ParseContext, Parsed, ReplyRef, Unwrapped,
};
use crate::sharing::{Remote, Share};
use crate::spoiler::{Text, Written};
use crate::timeline::Timelines;

/// Messages requested per MAM page.
const MAM_PAGE: usize = 30;
/// The content type of encrypted uploads.
const ENCRYPTED_MIME: &str = "application/octet-stream";
/// Names Vireo in entity capabilities (XEP-0115), which every contact
/// sees.
const CAPS_NODE: &str = "https://caelum.im/vireo";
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

/// What runs the app's accounts.
pub const BACKEND: caelum_core::Backend = caelum_core::Backend {
    run: |ctx| Box::pin(run(ctx)),
    live_share_until: |_, _| None,
};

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
    /// When the oldest message fetched so far was sent.
    reached: Option<i64>,
    /// Pages asked for.
    pages: u32,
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
    duration_ms: Option<u64>,
    /// Encrypt the file and share it in an OMEMO message (XEP-0454,
    /// XEP-0448).
    encrypt: bool,
    /// The message it goes in.
    draft: Box<Draft>,
}

/// How the user listed a contact, as the roster keeps it.
#[derive(Clone, Default)]
struct Listed {
    name: Option<String>,
    groups: Vec<tokio_xmpp::parsers::roster::Group>,
}

/// A file to send, and what goes with it.
struct Outgoing {
    path: PathBuf,
    caption: String,
    reply_to: Option<String>,
    /// The thread to send it in, by a message in it, or that starts it.
    thread: Option<String>,
    mentions: Vec<Member>,
    voice: Option<Recording>,
}

impl Outgoing {
    /// A file with nothing but this caption, which may be empty.
    fn new(path: PathBuf, caption: String) -> Self {
        Self {
            path,
            caption,
            reply_to: None,
            thread: None,
            mentions: Vec::new(),
            voice: None,
        }
    }
}

/// A text of the user's as a stanza that lacks its body, as that may have
/// to be encrypted.
struct Draft {
    stanza: XmppMessage,
    /// The body; empty for a file without a caption.
    body: String,
}

/// Where an attachment's content is.
enum MediaSource {
    /// An own upload, still on disk.
    Local(PathBuf),
    Remote(Remote),
}

/// How long a voice message is, in milliseconds, and its waveform.
type Recording = (u64, Vec<u16>);

/// Results of work the session spawned.
enum Internal {
    Uploaded {
        conversation: BareJid,
        id: String,
        share: Box<Share>,
        draft: Box<Draft>,
    },
    UploadFailed {
        conversation: BareJid,
        id: String,
        error: String,
    },
    /// A file to forward was downloaded to `path`: send it.
    Forward {
        to: BareJid,
        path: PathBuf,
        caption: String,
    },
    /// A picture for the user's own sticker pack was uploaded.
    StickerUploaded(Result<Box<Share>>),
}

struct Session {
    ctx: BackendContext,
    client: Connection,
    own: BareJid,
    server: String,
    password: String,
    ever_online: bool,
    /// There is a stream now: what is sent need not wait for one.
    online: bool,
    /// Connection attempts reported by [`ReportingConnector`].
    attempts: mpsc::UnboundedReceiver<Attempt>,
    /// Attempts started since the stream was last online.
    attempts_since_online: u32,
    /// Lost connections the user was told of while a stanza waited to be
    /// sent, whose events are yet to come.
    drops_told: u32,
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
    /// Messages known here, for corrections, reactions and replies.
    timelines: Timelines,
    /// What is kept of them on this device.
    messages: messages::MessageStore,
    /// Conversations read while offline, for others to be told.
    read_offline: HashSet<BareJid>,
    http: reqwest::Client,
    upload: Option<UploadService>,
    /// disco#info queries looking for an upload service.
    upload_probes: HashSet<String>,
    /// The server has not yet said what services it offers.
    awaiting_items: bool,
    /// Files to send once the server's upload service is known.
    waiting_files: Vec<(BareJid, Outgoing)>,
    /// Attachments the UI asked for whose address the sender has yet to
    /// send: the message, and whether as a thumbnail.
    waiting_media: Vec<(ConversationId, String, bool)>,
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
    listed: HashMap<BareJid, Listed>,
    /// What people call themselves, the user included.
    nicknames: HashMap<BareJid, String>,
    /// Contacts to ask for theirs.
    unnamed: Vec<BareJid>,
    people: people::PeopleSession,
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
    own_presence: caelum_core::OwnPresence,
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
    notifications: NotificationQueue,
    mds: mds::MdsSession,
    contact_notify: contact_notify::ContactNotifySession,
    catch_up: CatchUp,
    moderation: moderation::ModerationSession,
    threads: threads::ThreadSession,
    /// Searches of the archive.
    search: search::SearchSession,
    stickers: stickers::StickerSession,
    /// The people the user blocked (XEP-0191).
    blocking: blocking::BlockSession,
    /// Changes to the account and its picture.
    account: account::AccountSession,
    /// The public rooms the user is browsing.
    directory: directory::DirectorySession,
    calls: calls::CallSession,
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
        let catch_up = CatchUp::load(&ctx.storage, &ctx.account);
        let calls = calls::CallSession::load(&ctx.storage, &ctx.account);
        let (client, attempts) = connect(
            &own,
            &resource,
            &server,
            &password,
            sasl2(&ctx, &catch_up),
            saved_stream,
        )?;
        let (internal_tx, internal) = mpsc::unbounded_channel();
        ctx.events.send(BackendEvent::Status("Connecting…".into()));
        let notifications = NotificationQueue::start(ctx.events.clone());
        Ok(Self {
            ctx,
            client,
            own,
            server,
            password,
            ever_online: false,
            online: false,
            attempts,
            attempts_since_online: 0,
            drops_told: 0,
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
            messages: Default::default(),
            read_offline: HashSet::new(),
            http: media::client(),
            upload: None,
            upload_probes: HashSet::new(),
            awaiting_items: false,
            waiting_files: Vec::new(),
            waiting_media: Vec::new(),
            slots: HashMap::new(),
            uploads: HashMap::new(),
            internal_tx,
            internal,
            subscriptions: HashMap::new(),
            listed: HashMap::new(),
            nicknames: HashMap::new(),
            unnamed: Vec::new(),
            people: people::PeopleSession::default(),
            asking: HashSet::new(),
            requests: HashSet::new(),
            resources: HashMap::new(),
            statuses: HashMap::new(),
            own_presence: caelum_core::OwnPresence {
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
            notifications,
            mds: mds::MdsSession::default(),
            contact_notify: Default::default(),
            catch_up,
            moderation: moderation::ModerationSession::default(),
            directory: directory::DirectorySession::default(),
            threads: threads::ThreadSession::new(),
            search: search::SearchSession::default(),
            stickers: stickers::StickerSession::default(),
            blocking: blocking::BlockSession::default(),
            account: account::AccountSession::default(),
            calls,
        })
    }

    async fn run(mut self) {
        self.load_notify_levels();
        self.load_unsaved_levels();
        self.load_own_presence();
        self.load_answers();
        self.load_rooms();
        self.load_avatars();
        self.load_vcard_photo();
        self.load_nicknames();
        self.load_pack_order();
        self.load_follows();
        if matches!(self.ctx.mode, StartMode::Restore) {
            self.open_omemo_early();
            self.load_chats();
        }
        let mut tick = caelum_core::rt::time::interval(Duration::from_secs(5));
        let mut look = caelum_core::rt::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    self.expire_typing();
                    if let Err(e) = self.pump_queue().await {
                        log::warn!("xmpp: {e:#}");
                    }
                    if let Err(e) = self.calls_on_time().await {
                        log::warn!("xmpp: {e:#}");
                    }
                    self.save_omemo_history();
                    self.save_messages();
                    self.save_seen();
                }
                _ = look.tick(), if self.calls.are_any() => self.follow_network(),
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
                            self.finish_calls().await;
                            self.logout().await;
                            return;
                        }
                        BackendCommand::Shutdown => break,
                        other => {
                            if let Err(e) = self.handle(other).await {
                                self.ctx.events.error(format!("{e:#}"));
                            }
                        }
                    }
                }
            }
        }
        self.finish_calls().await;
        self.save_omemo_history();
        self.save_messages();
        self.save_seen();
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
            Attempt::Token(token) => {
                self.keep_token(token);
                return true;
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

    /// Keeps the token to sign in with for the next run, or forgets it.
    fn keep_token(&self, token: Option<FastToken>) {
        let (storage, account) = (&self.ctx.storage, &self.ctx.account);
        let Some(FastToken { mechanism, token }) = token else {
            storage.delete_secret(account, secret_keys::XMPP_TOKEN);
            return;
        };
        let token = format!("{mechanism} {token}");
        if let Err(e) = storage.set_secret(account, secret_keys::XMPP_TOKEN, &token) {
            log::warn!("keeping the token to sign in with: {e:#}");
        }
    }

    /// Returns `false` when the session must end.
    async fn handle_event(&mut self, event: Event) -> Result<bool> {
        match event {
            Event::Online { resumed, .. } => {
                self.online = true;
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
                } else if let Some(saved) = saved {
                    // A stream an earlier run left to the server.
                    log::info!("resumed the session left to the server");
                    self.restore_session(saved);
                    self.push_stream_started();
                    self.catch_up.stream_started();
                    self.on_resumed_stream().await?;
                } else {
                    self.catch_up.stream_started();
                    self.catch_up().await?;
                }
                self.catch_up_open().await?;
            }
            // The connection dropped (see `Connection`). Sign-in failures
            // come from the connection attempts instead. The stream may
            // still resume, so its state is kept until a new one starts.
            Event::Disconnected(error) => {
                self.online = false;
                // A server may close the stream of an account it closed
                // instead of answering (XEP-0077 §3.2).
                if self.account.removing() {
                    self.account.removed = true;
                    return Ok(true);
                }
                if self.drops_told > 0 {
                    self.drops_told -= 1;
                    return Ok(true);
                }
                let error = match &error {
                    tokio_xmpp::Error::StreamError(error) => Some(error),
                    _ => None,
                };
                if let Some(event) = connection_lost(error, self.ever_online) {
                    self.ctx.events.send(event);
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
            room.visitors.clear();
            room.ids.clear();
        }
        self.muc.bookmarks = None;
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
        self.stickers.stream_started();
        self.forget_pages();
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
        // Vireo changes the password and closes the account itself.
        self.ctx.events.send(AccountEvent::AccountPage(None));
        Ok(())
    }

    /// Takes up the stream again with the password just changed, so that
    /// later reconnections sign in with it: the current stream is left to
    /// the server and resumed by a connection that knows the new password,
    /// or replaced by a new one where it cannot be resumed.
    fn reconnect_with_password(&mut self) -> Result<()> {
        let saved = self.client.resumption();
        let resource = hibernate::resource(&self.ctx.account);
        // The server takes back its tokens when the password changes.
        self.keep_token(None);
        let (client, attempts) = connect(
            &self.own,
            &resource,
            &self.server,
            &self.password,
            sasl2(&self.ctx, &self.catch_up),
            saved,
        )?;
        let old = std::mem::replace(&mut self.client, client);
        self.client
            .set_inactive(self.in_background || self.push.woken);
        self.attempts = attempts;
        self.attempts_since_online = 0;
        self.drops_told = 0;
        self.last_attempt_failed = false;
        caelum_core::rt::spawn(old.hibernate());
        Ok(())
    }

    /// Session setup after a fresh (not resumed) stream: presence, roster,
    /// carbons, and rejoining rooms.
    async fn on_new_stream(&mut self) -> Result<()> {
        self.catch_up.stream_started();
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
        self.ask_account_features().await?;
        self.blocking_stream_started().await?;
        self.rooms_stream_started().await?;
        self.mds_stream_started().await?;
        self.contact_notify_stream_started().await?;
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
        self.ask_account_features().await?;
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
        self.contact_notify_stream_started().await?;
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
            if !self.on_call_message_error(&message).await? {
                self.on_message_error(&message);
            }
            return Ok(());
        }
        if self.on_avatar_event(&message)
            || self.on_nickname_event(&message)
            || self.on_mds_event(&message)
            || self.on_contact_notify_event(&message)
            || self.on_bookmarks_event(&message).await?
            || self.on_pep_event(&message).await?
        {
            return Ok(());
        }
        if self.on_invitation(&message).await? {
            // Or catching up brings it back after it was answered.
            self.catch_up.came(&message, &self.own);
            return Ok(());
        }
        if self.on_ask_to_write(&message) || self.on_room_notice(&message).await? {
            return Ok(());
        }
        let unwrapped = parse::unwrap(message, &self.own);
        if let Envelope::Archive {
            query_id: Some(query_id),
            ..
        } = &unwrapped.envelope
            && self.search.is_search(query_id)
        {
            self.on_search_result(unwrapped);
            return Ok(());
        }
        if let Envelope::Archive {
            query_id: Some(query_id),
            result_id,
            archive,
        } = &unwrapped.envelope
            && self.catch_up.is_query(query_id)
        {
            if *archive == self.own {
                self.catch_up.found(result_id.clone(), unwrapped);
            }
            return Ok(());
        }
        if !matches!(unwrapped.envelope, Envelope::Archive { .. }) {
            self.catch_up.came(&unwrapped.message, &self.own);
        }
        self.on_unwrapped(unwrapped, None).await
    }

    /// Handles a message freed of its wrapper. `missed` for one that came
    /// while there was no session (see `catch_up`), and whether it is still
    /// unread.
    async fn on_unwrapped(&mut self, mut unwrapped: Unwrapped, missed: Option<bool>) -> Result<()> {
        let mut archive_query = None;
        if let Envelope::Archive {
            query_id, archive, ..
        } = &unwrapped.envelope
            && missed.is_none()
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
        if calls::is_about_call(&unwrapped.message.payloads) {
            if archive_query.is_none() {
                self.on_call_message(&unwrapped).await?;
            }
            self.keep_call(unwrapped, archive_query.as_ref(), missed);
            return Ok(());
        }
        let live =
            missed.unwrap_or(unwrapped.envelope != Envelope::CarbonSent && archive_query.is_none());
        let archived = archive_query.is_some() || missed.is_some();
        let sender = self.real_sender(&unwrapped.message, archived);
        let incoming = self
            .decrypt_incoming(&mut unwrapped.message, sender.as_ref(), archived)
            .await;
        if incoming == Incoming::KeysOnly {
            return Ok(());
        }
        // OMEMO 2 puts the body inside the envelope. Evaluate markable
        // messages after decryption, once the actual body is available.
        match unwrapped.envelope {
            Envelope::Live => self.on_signals(&unwrapped.message, true).await?,
            Envelope::CarbonReceived => self.on_signals(&unwrapped.message, false).await?,
            Envelope::Archive { .. } if missed.is_some() => {
                self.on_signals(&unwrapped.message, live).await?
            }
            Envelope::CarbonSent | Envelope::Archive { .. } => {}
        }
        if archive_query.as_ref().is_none_or(|asked| {
            unwrapped.message.from.as_ref().map(Jid::to_bare).as_ref() == Some(asked)
        }) {
            self.on_room_marker(&unwrapped);
        }
        let parsed = {
            let rooms = &self.rooms;
            let roster = &self.roster;
            let room_nick = |jid: &BareJid| rooms.get(jid).map(|r| r.nick.clone());
            let contact_name = |jid: &BareJid| roster.get(jid).map(|c| c.name.clone());
            let cx = ParseContext {
                own: &self.own,
                room_nick: &room_nick,
                contact_name: &contact_name,
            };
            parse::parse(unwrapped, &cx)
        };
        let Some(mut parsed) = parsed else {
            return Ok(());
        };
        match incoming {
            Incoming::Decrypted => parsed.message.encrypted = true,
            Incoming::Failed => {
                parsed.message.encrypted = true;
                parsed.message.kind = caelum_core::MessageKind::Undecryptable;
            }
            Incoming::Plain | Incoming::KeysOnly => {}
        }
        if let Some(expected) = &archive_query
            && *expected != parsed.conversation
        {
            return Ok(());
        }
        self.load_messages(&parsed.conversation);
        if archive_query.is_some()
            && let Some(history) = self.history.get_mut(&parsed.conversation)
        {
            let at = parsed.message.timestamp_ms;
            history.reached = Some(history.reached.map_or(at, |reached| reached.min(at)));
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
        // The user's own from before a nickname change too, but not those of
        // someone who had their nickname earlier.
        if let Some(id) = &parsed.occupant_id
            && let Some(own) = self
                .rooms
                .get(&parsed.conversation)
                .and_then(|r| r.own_occupant_id.as_ref())
        {
            parsed.message.own = id == own;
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
                let mention = live && self.mentions_user(&parsed);
                let newer = missed
                    .and_then(|_| self.roster.get_mut(&parsed.conversation))
                    .filter(|c| c.last_activity_ms > Some(parsed.message.timestamp_ms));
                if let Some(contact) = newer {
                    // Something came since, which the preview keeps to.
                    if live && !parsed.message.own && !self.open.contains(&parsed.conversation) {
                        contact.unread += 1;
                        self.ctx
                            .events
                            .send(RoomEvent::ConversationUpserted(contact.clone()));
                    }
                } else {
                    self.touch_conversation(
                        &parsed.conversation,
                        parsed.group,
                        &parsed.message,
                        live,
                        mention,
                    );
                }
                if live {
                    self.count_in_thread(&parsed);
                    self.notify_message(
                        &parsed.conversation,
                        parsed.group,
                        &parsed.message,
                        parsed.thread.as_deref(),
                        mention,
                    )
                    .await?;
                }
            }
        }
        let conversation = parsed.conversation.clone();
        self.apply(parsed);
        self.tell_unread_threads(&conversation);
        Ok(())
    }

    /// Whether a group chat message mentions the user: by saying so, by
    /// answering a message of theirs, or, when it does not say whom it
    /// mentions, by having their nickname in its text.
    fn mentions_user(&self, parsed: &Parsed) -> bool {
        let Some(room) = self
            .rooms
            .get(&parsed.conversation)
            .filter(|_| parsed.group)
        else {
            return false;
        };
        let answers = parsed.reply.as_ref().is_some_and(|reply| {
            self.timelines
                .get(&parsed.conversation, &reply.id)
                .is_some_and(|m| m.own)
        });
        if answers {
            return true;
        }
        if parsed.mentions.is_empty() {
            return caelum_core::mentions(&parsed.message.body, &room.nick);
        }
        mention::Mentioned {
            own: &self.own,
            room: &parsed.conversation,
            nick: &room.nick,
            occupant_id: room
                .own_occupant_id
                .as_deref()
                .filter(|_| room.occupant_ids),
            by_all: room.may_call_everyone(room.power_of(&parsed.message.sender_name)),
            active: !self.in_background,
        }
        .is_among(&parsed.mentions)
    }

    /// Records a message or an action on one, and shows what changed.
    fn apply(&mut self, mut parsed: Parsed) {
        if parsed.message.sender_avatar.is_none() {
            parsed.message.sender_avatar = self.sender_avatar(&parsed);
        }
        let conversation = parsed.conversation.clone();
        let group = parsed.group;
        self.load_messages(&conversation);
        self.index_change(&parsed);
        let messages = self.timelines.apply(parsed);
        self.index_messages(&conversation, &messages);
        self.fetch_waiting_media();
        for message in &messages {
            let deleted = message.kind == caelum_core::MessageKind::Redacted;
            if deleted && message.own {
                self.uploads.remove(&message.id);
            }
            let call = matches!(message.kind, caelum_core::MessageKind::Call(_));
            if (deleted || message.edited || call)
                && self.latest.get(&conversation) == Some(&message.id)
            {
                self.touch_conversation(&conversation, group, message, false, false);
            }
        }
        self.show_messages(&conversation, messages);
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
    fn apply_own(&mut self, conversation: &BareJid, action: Action, text: Option<Text>) {
        let own_sender = self.own_sender(conversation);
        let mut message = Message::text(self.next_id("local"), own_sender, "", now_ms());
        message.own = true;
        if let Some(text) = text {
            // A correction keeps the command of an action, for the message
            // it changes to tell.
            message.body = match text.kind {
                MessageKind::Emote => format!("/me {}", text.body),
                _ => text.body,
            };
            message.formatted = text.formatted;
        }
        let room = self.rooms.get(conversation);
        self.apply(Parsed {
            occupant_id: room
                .filter(|room| room.occupant_ids)
                .and_then(|room| room.own_occupant_id.clone()),
            ..Parsed::own(conversation.clone(), room.is_some(), message, action)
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
        let mut keys = self.timelines.own_reactions(&to, &id);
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
        self.apply_own(&to, Action::Reactions { target, keys }, None);
        Ok(())
    }

    async fn edit_message(&mut self, to: BareJid, id: String, body: String) -> Result<()> {
        self.require_sendable(&to)?;
        let original = self.own_message(&to, &id)?;
        if original.kind == caelum_core::MessageKind::Redacted {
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
        let Written {
            wire,
            spoiler,
            shown,
        } = Written::new(body);
        stanza.payloads.extend(spoiler);
        if self.encryption_enabled(&to) {
            self.apply_own(&to, Action::Correction { target }, Some(shown));
            return self
                .queue_encrypted(QueuedSend {
                    to,
                    id,
                    stanza,
                    body: wire,
                    deadline: Self::key_deadline(),
                    then: None,
                })
                .await;
        }
        stanza.bodies.insert(Lang(String::new()), wire);
        self.send(stanza.into()).await?;
        self.apply_own(&to, Action::Correction { target }, Some(shown));
        Ok(())
    }

    async fn delete_message(&mut self, to: BareJid, id: String) -> Result<()> {
        let theirs = self.timelines.get(&to, &id).is_some_and(|m| !m.own);
        if theirs && self.rooms.contains_key(&to) {
            return self.moderate_message(to, &id).await;
        }
        self.own_message(&to, &id)?;
        let target = self.reference(&to, &id)?;
        let group = self.rooms.contains_key(&to);
        self.send_retraction(&to, &target).await?;
        for link in self.timelines.link_references(&to, &id, group) {
            self.send_retraction(&to, &link).await?;
        }
        self.apply_own(&to, Action::Retraction { target }, None);
        Ok(())
    }

    async fn send_retraction(&mut self, to: &BareJid, target: &str) -> Result<()> {
        let (_, mut stanza) = self.stanza_to(to);
        stanza
            .bodies
            .insert(Lang(String::new()), RETRACT_FALLBACK.to_owned());
        stanza.payloads.push(
            Element::builder("retract", NS_RETRACT)
                .attr(xml_ncname!("id").into(), target)
                .build(),
        );
        stanza.payloads.push(
            Element::builder("fallback", NS_FALLBACK)
                .attr(xml_ncname!("for").into(), NS_RETRACT)
                .build(),
        );
        stanza.payloads.push(hint("store"));
        self.send(stanza.into()).await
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
                    self.set_typing(&peer, nick.clone(), typing);
                }
                if signals.markable && has_body && nick != self.rooms[&peer].nick {
                    self.expect_marker(message, &peer);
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
                if signals.received.is_some() || signals.displayed.is_some() {
                    self.load_messages(&peer);
                }
                if let Some(id) = signals.received {
                    self.timelines.receipt(&peer, &id, MessageState::Delivered);
                    self.ctx.events.send(TimelineEvent::Receipt {
                        conversation: conversation.clone(),
                        message_id: id,
                        state: MessageState::Delivered,
                    });
                }
                if let Some(id) = signals.displayed {
                    self.timelines.receipt(&peer, &id, MessageState::Read);
                    self.ctx.events.send(TimelineEvent::Receipt {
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
            .unwrap_or_else(|| self.name_of(jid))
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
        self.ctx.events.send(TimelineEvent::Typing {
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
        if let Some(listed) = self.listed.get(jid) {
            conversation.tags = listed.groups.iter().map(|g| g.0.clone()).collect();
        }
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
                .send(RoomEvent::ConversationUpserted(entry.clone()));
        }
    }

    fn on_message_error(&mut self, message: &XmppMessage) {
        let Some(id) = message.id.as_ref().map(|i| i.0.clone()) else {
            return;
        };
        if let Some(conversation) = self.pending.remove(&id) {
            self.show_state(&conversation, &id, MessageState::Failed);
        }
    }

    /// Updates the conversation preview, creating it for unknown senders.
    /// `mention` says whether a live message mentions the user.
    fn touch_conversation(
        &mut self,
        jid: &BareJid,
        group: bool,
        message: &Message,
        live: bool,
        mention: bool,
    ) {
        self.latest.insert(jid.clone(), message.id.clone());
        let open = self.open.contains(jid);
        let action = message.kind == caelum_core::MessageKind::Emote;
        let conversation = if group {
            let preview = match action {
                true => format!("{} {}", message.sender_name, message.open_text()),
                false => format!("{}: {}", message.sender_name, message.preview()),
            };
            if let Some(room) = self.rooms.get_mut(jid) {
                room.preview = Some((preview, message.timestamp_ms));
                if live && !message.own && !open {
                    room.unread = room.unread.saturating_add(1);
                    if mention {
                        room.mentions = room.mentions.saturating_add(1);
                    }
                }
            }
            self.room_conversation(jid)
        } else {
            let encrypted = self.encryption_enabled(jid);
            let fresh = self.direct_conversation(jid, &self.name_of(jid));
            let entry = self.roster.entry(jid.clone()).or_insert(fresh);
            entry.encrypted = encrypted;
            entry.last_message = Some(match action {
                true => format!("{} {}", message.sender_name, message.open_text()),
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
            .send(RoomEvent::ConversationUpserted(conversation));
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
                } else if let Some(kind) = self.contact_notify.iqs.remove(&id) {
                    self.on_contact_notify_iq(kind, Ok(payload)).await?;
                    self.catch_up().await?;
                } else if self.catch_up.is_query(&id) {
                    self.on_missed(Ok(payload)).await?;
                } else if let Some(kind) = self.moderation.iqs.remove(&id) {
                    self.on_moderation_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.directory.iqs.remove(&id) {
                    self.on_directory_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.people.iqs.remove(&id) {
                    self.on_people_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.search.iqs.remove(&id) {
                    self.on_search_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.stickers.iqs.remove(&id) {
                    let result = self.on_sticker_iq(kind, Ok(payload)).await;
                    self.show_failure(result);
                } else if let Some(file) = self.stickers.slots.remove(&id) {
                    self.on_sticker_slot(file, Ok(payload));
                } else if let Some(kind) = self.muc.iqs.remove(&id) {
                    self.on_muc_iq(kind, Ok(payload)).await?;
                    self.flush_answers().await;
                } else if let Some(kind) = self.push.iqs.remove(&id) {
                    self.on_push_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.blocking.iqs.remove(&id) {
                    self.on_block_iq(kind, Ok(payload));
                } else if let Some(kind) = self.account.iqs.remove(&id) {
                    self.on_account_iq(kind, Ok(payload)).await?;
                } else if let Some(kind) = self.calls.iqs.remove(&id) {
                    self.on_call_iq(kind, Ok(payload)).await?;
                } else if id == "roster" {
                    if let Some(payload) = payload {
                        self.set_roster(Roster::try_from(payload)?, true);
                    }
                    self.answers.roster_ready = true;
                    self.flush_answers().await;
                    self.hear_waiting_calls().await?;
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
                    self.on_mam_fin(&query_id, payload, from).await?;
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
                } else if let Some(kind) = self.contact_notify.iqs.remove(&id) {
                    self.on_contact_notify_iq(kind, Err(error)).await?;
                    self.catch_up().await?;
                } else if self.catch_up.is_query(&id) {
                    self.on_missed(Err(error)).await?;
                } else if let Some(kind) = self.moderation.iqs.remove(&id) {
                    self.on_moderation_iq(kind, Err(error)).await?;
                } else if let Some(kind) = self.directory.iqs.remove(&id) {
                    self.on_directory_iq(kind, Err(error)).await?;
                } else if let Some(kind) = self.people.iqs.remove(&id) {
                    self.on_people_iq(kind, Err(error)).await?;
                } else if let Some(kind) = self.search.iqs.remove(&id) {
                    self.on_search_iq(kind, Err(error)).await?;
                } else if let Some(kind) = self.stickers.iqs.remove(&id) {
                    let result = self.on_sticker_iq(kind, Err(error)).await;
                    self.show_failure(result);
                } else if let Some(file) = self.stickers.slots.remove(&id) {
                    self.on_sticker_slot(file, Err(error));
                } else if let Some(kind) = self.muc.iqs.remove(&id) {
                    self.on_muc_iq(kind, Err(error)).await?;
                } else if id == "roster" {
                    // An unavailable roster grants no permission to send
                    // displayed markers. Replies still have a destination.
                    self.subscriptions.clear();
                    self.answers.roster_ready = true;
                    self.flush_answers().await;
                    self.hear_waiting_calls().await?;
                } else if let Some(kind) = self.calls.iqs.remove(&id) {
                    self.on_call_iq(kind, Err(error)).await?;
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
                        self.archive_answered(&query.conversation).await?;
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
                    self.ask_new_names().await?;
                } else if from_server && self.on_block_push(&payload) {
                    // Blocks made by any client of the account (XEP-0191 §3.3).
                    self.send(result_to(from, id)).await?;
                } else if payload.is("jingle", calls::NS_JINGLE)
                    && let Some(from) = from
                {
                    self.on_jingle(from, id, payload).await?;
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
            for (to, file) in std::mem::take(&mut self.waiting_files) {
                if let Err(e) = self.send_file(to, file).await {
                    self.ctx.events.error(format!("{e:#}"));
                }
            }
            self.next_pack_edit().await;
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
        if people::is_directory(&info) && self.people.directory.is_none() {
            log::info!("people directory: {jid}");
            self.people.directory = Some(jid.clone());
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
        caelum_core::rt::spawn(async move {
            let headers: Vec<(&'static str, String)> = slot
                .put
                .headers
                .iter()
                .map(|h| (h.name.as_str(), h.value.clone()))
                .collect();
            let result = async {
                let path = upload.file.path.clone();
                let encrypt = upload.encrypt;
                let picture = upload.file.kind == AttachmentKind::Image;
                let sealed = caelum_core::rt::spawn_blocking(move || {
                    let body = caelum_core::fs::read(path)?;
                    let thumbnail = picture.then(|| sharing::thumbnail(&body)).flatten();
                    let size = body.len() as u64;
                    let hash = sharing::hash(&body, &Algo::Sha_256);
                    std::io::Result::Ok(if encrypt {
                        let (sealed, key) = caelum_omemo::payload::seal_file(&body);
                        (sealed, size, hash, Some(key), thumbnail)
                    } else {
                        (body, size, hash, None, thumbnail)
                    })
                });
                let (body, size, hash, key, thumbnail) = sealed.await?;
                let mime = match key {
                    Some(_) => ENCRYPTED_MIME,
                    None => &upload.file.mime,
                };
                media::upload(&http, &slot.put.url, &headers, body, mime).await?;
                anyhow::Ok(Share {
                    name: upload.file.name.clone(),
                    mime: upload.file.mime.clone(),
                    size,
                    hash,
                    dimensions: upload.file.dimensions,
                    duration_ms: upload.duration_ms,
                    url: slot.get.url,
                    key,
                    thumbnail,
                })
            }
            .await;
            let _ = done.send(match result {
                Ok(share) => Internal::Uploaded {
                    conversation: upload.conversation,
                    id: upload.id,
                    share: Box::new(share),
                    draft: upload.draft,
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
            Internal::Forward { to, path, caption } => {
                self.send_file(to, Outgoing::new(path, caption)).await?
            }
            Internal::StickerUploaded(result) => self.on_sticker_uploaded(result).await,
            Internal::Uploaded {
                conversation,
                id,
                share,
                draft,
            } => self.send_uploaded(conversation, id, *share, draft).await?,
            Internal::UploadFailed {
                conversation,
                id,
                error,
            } => self.upload_failed(&conversation, &id, &error),
        }
        Ok(())
    }

    /// Sends the message of an uploaded file. One with a caption is
    /// followed by the link, for clients that do not know the file from its
    /// description.
    async fn send_uploaded(
        &mut self,
        to: BareJid,
        id: String,
        share: Share,
        draft: Box<Draft>,
    ) -> Result<()> {
        let encrypted = share.key.is_some();
        let link = match &share.key {
            Some(key) => match media::encrypted_link(&share.url, &key.fragment()) {
                Ok(link) => link,
                Err(e) => {
                    self.upload_failed(&to, &id, &format!("{e:#}"));
                    return Ok(());
                }
            },
            None => share.url.clone(),
        };
        self.timelines
            .set_media(&to, &id, Remote::link(link.clone()));
        let group = self.rooms.contains_key(&to);
        let Draft {
            mut stanza,
            body: caption,
        } = *draft;
        stanza.payloads.push(ChatState::Active.into());
        if !group {
            stanza.payloads.push(receipts::Request.into());
        }
        if self.wants_markers(&to) {
            stanza.payloads.push(Markable.into());
        }
        // An out-of-band link would tell the server where the file is.
        let oob = (!encrypted).then(|| {
            Element::from(Oob {
                url: link.clone(),
                desc: None,
            })
        });
        let (body, then) = if caption.is_empty() {
            stanza.payloads.extend(oob);
            stanza.payloads.extend(share.elements());
            (link, None)
        } else {
            stanza.payloads.push(share.captioned());
            let (link_id, mut second) = self.stanza_to(&to);
            second.thread = stanza.thread.clone();
            second.payloads.extend(oob);
            second.payloads.extend(share.link(&id));
            if !group {
                // In a room it comes back, with the id that counts there.
                self.timelines.link_sent(&to, &id, &link_id, now_ms());
            }
            (caption, Some((link_id, second, link)))
        };
        self.dispatch(to, id, stanza, body, encrypted, then).await
    }

    /// Sends a message that shows here already, with its body, encrypted or
    /// not, and tells what becomes of it. `then` goes right after it, if it
    /// goes: an id, a stanza and its body.
    async fn dispatch(
        &mut self,
        to: BareJid,
        id: String,
        mut stanza: XmppMessage,
        body: String,
        encrypted: bool,
        then: Option<(String, XmppMessage, String)>,
    ) -> Result<()> {
        if encrypted {
            let deadline = Self::key_deadline();
            let then = then.map(|(id, stanza, body)| {
                Box::new(QueuedSend {
                    to: to.clone(),
                    id,
                    stanza,
                    body,
                    deadline,
                    then: None,
                })
            });
            return self
                .queue_encrypted(QueuedSend {
                    to,
                    id,
                    stanza,
                    body,
                    deadline,
                    then,
                })
                .await;
        }
        stanza.bodies.insert(Lang(String::new()), body);
        if self.send(stanza.into()).await.is_err() {
            self.show_state(&to, &id, MessageState::Failed);
            return Ok(());
        }
        self.pending.insert(id.clone(), to.clone());
        // Group messages stay "sending" until the room reflects them.
        if !self.rooms.contains_key(&to) {
            self.show_state(&to, &id, MessageState::Sent);
        }
        if let Some((_, mut second, link)) = then {
            second.bodies.insert(Lang(String::new()), link);
            self.send(second.into()).await?;
        }
        Ok(())
    }

    /// Tells the user what went wrong with something they asked for.
    fn show_failure(&self, result: Result<()>) {
        if let Err(e) = result {
            self.ctx.events.error(format!("{e:#}"));
        }
    }

    fn upload_failed(&mut self, conversation: &BareJid, id: &str, error: &str) {
        self.show_state(conversation, id, MessageState::Failed);
        self.ctx.events.error(error);
    }

    fn show_state(&mut self, conversation: &BareJid, id: &str, state: MessageState) {
        if let Some(message) = self.timelines.set_state(conversation, id, state) {
            self.index_messages(conversation, std::slice::from_ref(&message));
            self.show_messages(conversation, vec![message]);
        }
    }

    /// Shows the file as an own message and asks for an upload slot. A
    /// voice message comes with how long it lasts and its waveform, which
    /// only the own message shows.
    async fn send_file(&mut self, to: BareJid, outgoing: Outgoing) -> Result<()> {
        self.require_sendable(&to)?;
        if self.upload.is_none() && self.discovering() {
            self.waiting_files.push((to, outgoing));
            return Ok(());
        }
        let Outgoing {
            path,
            caption,
            reply_to,
            thread,
            mentions,
            voice,
        } = outgoing;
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
        let (draft, shown, reply) = self.compose(&to, &id, caption, reply_to, thread, &mentions)?;
        let own_sender = self.own_sender(&to);
        let mut echo = Message::text(id.clone(), own_sender, shown.body, now_ms());
        echo.kind = shown.kind;
        echo.formatted = shown.formatted;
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
            sticker_pack: None,
            has_thumbnail: false,
        });
        if let Some(room) = self.rooms.get(&to) {
            echo.sender_name = room.nick.clone();
        }
        self.touch_conversation(&to, group, &echo, false, false);
        self.apply(Parsed {
            stanza_id: Some(id.clone()),
            reply,
            thread: draft.stanza.thread.as_ref().map(|t| t.id.clone()),
            ..Parsed::own(to.clone(), group, echo, Action::New)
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
                duration_ms,
                encrypt,
                draft: Box::new(draft),
            },
        );
        self.send(Iq::from_get(iq_id, request).with_to(service.jid).into())
            .await
    }

    /// Loads an attachment for the UI: an own upload from its file, others
    /// from their URL. Previews from people not in the roster wait for the
    /// user to ask, since loading one tells the file's host our address.
    fn fetch_media(
        &mut self,
        conversation: ConversationId,
        message_id: String,
        thumbnail: bool,
    ) -> Result<()> {
        let jid = BareJid::new(&conversation.0)?;
        // The small picture its message holds, if any, shows at once, and
        // alone where the file does not load by itself.
        let held = thumbnail
            .then(|| self.timelines.thumbnail(&jid, &message_id))
            .flatten()
            .filter(|_| !self.uploads.contains_key(&message_id));
        let shown = held.is_some();
        if let Some(data) = held {
            self.ctx.events.send(MediaEvent::Media {
                conversation: conversation.clone(),
                message_id: message_id.clone(),
                thumbnail,
                whole: false,
                result: Ok(data),
            });
            let message = self.timelines.get(&jid, &message_id);
            let file = message.and_then(|m| m.file(&message_id)?.attachment);
            if file.is_none_or(|file| file.kind != AttachmentKind::Image) {
                return Ok(());
            }
        }
        if self.awaits_address(&conversation, &message_id) {
            self.waiting_media
                .push((conversation, message_id, thumbnail));
            return Ok(());
        }
        let source = self.media_source(&conversation, &message_id)?;
        if thumbnail && let MediaSource::Remote(_) = source {
            let trusted = self.rooms.contains_key(&jid)
                || self.roster.contains_key(&jid) && self.subscriptions.contains_key(&jid);
            if !trusted && shown {
                return Ok(());
            }
            if !trusted {
                self.ctx.events.send(MediaEvent::Media {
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
        caelum_core::rt::spawn(async move {
            let result = match source {
                MediaSource::Local(path) => {
                    caelum_core::rt::spawn_blocking(move || caelum_core::fs::read(path))
                        .await
                        .map_err(Into::into)
                }
                MediaSource::Remote(remote) => {
                    media::download(&http, &remote, thumbnail.then_some(PREVIEW_LIMIT)).await
                }
            };
            // The small picture stays where the file is too large, or gone.
            if let Err(e) = &result
                && shown
            {
                log::info!("the picture behind a thumbnail: {e:#}");
                return;
            }
            events.send(MediaEvent::Media {
                conversation,
                message_id,
                thumbnail,
                whole: true,
                result: result.map(Arc::new).map_err(|e| format!("{e:#}")),
            });
        });
        Ok(())
    }

    /// Whether a message shares a file whose address the sender has yet to
    /// send.
    fn awaits_address(&self, conversation: &ConversationId, id: &str) -> bool {
        BareJid::new(&conversation.0).is_ok_and(|jid| {
            self.timelines
                .get(&jid, id)
                .is_some_and(|m| m.attachment.is_some())
                && self.timelines.media(&jid, id).is_none()
        }) && !self.uploads.contains_key(id)
    }

    /// Loads the attachments asked for whose address came since.
    fn fetch_waiting_media(&mut self) {
        let (waiting, there) = std::mem::take(&mut self.waiting_media)
            .into_iter()
            .partition(|(conversation, id, _)| self.awaits_address(conversation, id));
        self.waiting_media = waiting;
        for (conversation, id, thumbnail) in there {
            if let Err(e) = self.fetch_media(conversation, id, thumbnail) {
                log::info!("an attachment asked for: {e:#}");
            }
        }
    }

    fn save_media(
        &self,
        conversation: ConversationId,
        message_id: String,
        path: PathBuf,
        early: bool,
    ) {
        let source = self.media_source(&conversation, &message_id);
        let http = self.http.clone();
        let events = self.ctx.events.clone();
        let watch = media::Watch {
            download: caelum_core::Download::new(events.clone(), conversation, message_id),
            early: early.then(|| path.clone()),
        };
        caelum_core::rt::spawn(async move {
            let saved = async {
                match source? {
                    MediaSource::Local(from) => {
                        caelum_core::media::save_attachment(&path, move |file| {
                            let mut source = caelum_core::fs::open(from)?;
                            std::io::copy(&mut source, file)?;
                            Ok(())
                        })
                        .await?;
                    }
                    MediaSource::Remote(remote) => {
                        let bytes = media::download_watched(&http, &remote, watch).await?;
                        caelum_core::media::save_attachment(&path, move |file| {
                            std::io::Write::write_all(file, &bytes)
                        })
                        .await?;
                    }
                }
                anyhow::Ok(())
            };
            match saved.await {
                Ok(()) => events.send(MediaEvent::Saved(path)),
                Err(e) => events.send(MediaEvent::SaveFailed {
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
        let further: Vec<Message> = self
            .timelines
            .get(&jid, &message_id)
            .map(|m| m.further_files().collect())
            .unwrap_or_default();
        self.forward_one(from.clone(), message_id, to.clone())
            .await?;
        for file in further {
            self.forward_one(from.clone(), file.id, to.clone()).await?;
        }
        Ok(())
    }

    /// Forwards a message with its first file, or a further file of one.
    async fn forward_one(
        &mut self,
        from: ConversationId,
        message_id: String,
        to: BareJid,
    ) -> Result<()> {
        let jid = BareJid::new(&from.0)?;
        let message = self
            .timelines
            .get(&jid, &message_id)
            .and_then(|m| m.file(&message_id))
            .ok_or_else(|| anyhow!("that message is no longer loaded"))?;
        if matches!(
            message.kind,
            MessageKind::Redacted
                | MessageKind::Undecryptable
                | MessageKind::Unsupported
                | MessageKind::Call(_)
        ) {
            anyhow::bail!("that message cannot be forwarded");
        }
        let body = match message.kind {
            MessageKind::Emote => format!("/me {}", message.body),
            _ => message.body,
        };
        let Some(attachment) = message.attachment else {
            return self.send_text(to, body, None, None, &[]).await;
        };
        let remote = match self.media_source(&from, &message_id)? {
            MediaSource::Local(path) => {
                return self.send_file(to, Outgoing::new(path, body)).await;
            }
            MediaSource::Remote(remote) => remote,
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
        caelum_core::rt::spawn(async move {
            let downloaded = async {
                let bytes = media::download(&http, &remote, None).await?;
                let path = dir.join(&name);
                caelum_core::fs::create_dir_all(&dir)?;
                caelum_core::fs::write(&path, bytes)?;
                anyhow::Ok(path)
            };
            match downloaded.await {
                Ok(path) => {
                    let _ = internal.send(Internal::Forward {
                        to,
                        path,
                        caption: body,
                    });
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
            .media(&jid, message_id)
            .map(MediaSource::Remote)
            .ok_or_else(|| anyhow!("that message has no attachment"))
    }

    fn set_roster(&mut self, roster: Roster, full: bool) {
        if full {
            // Those removed on another device meanwhile.
            let listed: HashSet<&BareJid> = roster.items.iter().map(|item| &item.jid).collect();
            let gone: Vec<BareJid> = self
                .subscriptions
                .keys()
                .filter(|jid| !listed.contains(jid))
                .cloned()
                .collect();
            for jid in gone {
                self.roster.remove(&jid);
                self.subscriptions.remove(&jid);
                self.listed.remove(&jid);
                self.asking.remove(&jid);
            }
        }
        for item in roster.items {
            if item.subscription == Subscription::Remove {
                self.roster.remove(&item.jid);
                self.subscriptions.remove(&item.jid);
                self.listed.remove(&item.jid);
                self.asking.remove(&item.jid);
                self.ctx
                    .events
                    .send(RoomEvent::ConversationRemoved(ConversationId(
                        item.jid.to_string(),
                    )));
                continue;
            }
            let sees = matches!(item.subscription, Subscription::To | Subscription::Both);
            let before = self
                .subscriptions
                .insert(item.jid.clone(), item.subscription.clone());
            if !full && sees && before.is_some_and(|before| before != item.subscription) {
                self.unnamed.push(item.jid.clone());
            }
            let listed = Listed {
                name: item.name.filter(|name| !name.trim().is_empty()),
                groups: item.groups,
            };
            self.listed.insert(item.jid.clone(), listed);
            let name = self.name_of(&item.jid);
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
            entry.tags = fresh.tags;
            if !full {
                self.ctx
                    .events
                    .send(RoomEvent::ConversationUpserted(entry.clone()));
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
        self.ctx.events.send(RoomEvent::ConversationsReset(list));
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
            return self.own_photo_named(&presence).await;
        }
        match presence.type_ {
            PresenceType::Subscribe => {
                self.on_request_name(&bare, &presence);
                return self.on_contact_request(bare).await;
            }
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
            let conversation = self.direct_conversation(&jid, &self.name_of(&jid));
            self.roster.insert(jid.clone(), conversation.clone());
            self.ctx
                .events
                .send(RoomEvent::ConversationUpserted(conversation));
        }
        if new {
            self.notify_contact_request(&jid).await?;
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
            self.send(self.contact_request_to(&jid).into()).await?;
        }
        self.update_contact(&jid);
        self.ctx
            .events
            .send(RoomEvent::ConversationReady(ConversationId(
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
                self.send(self.contact_request_to(&jid).into()).await?;
            }
        } else {
            let decline = Presence::new(PresenceType::Unsubscribed).with_to(jid.clone());
            self.send(decline.into()).await?;
        }
        self.update_contact(&jid);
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
                .send(RoomEvent::ConversationUpserted(c.clone()));
        }
        if !self.online {
            self.read_offline.insert(jid);
            return Ok(());
        }
        if self.rooms.contains_key(&jid) {
            self.mark_room_read(&jid).await?;
        } else if let Some(id) = self.unmarked.get(&jid).cloned()
            && self.shares_presence(&jid)
        {
            // To the bare JID, so every client of the contact sees it.
            let marker = XmppMessage::chat(Some(Jid::from(jid.clone())))
                .with_payloads(vec![Displayed { id: MessageId(id) }.into(), hint("store")]);
            self.send(marker.into()).await?;
        }
        // Those of an open conversation stay marked while the user is there.
        if !self.open.contains(&jid) {
            self.threads_read(&jid);
        }
        self.unmarked.remove(&jid);
        self.forget_answer(&jid);
        self.publish_displayed(&jid).await
    }

    /// The stanza of a text the user wrote, or for an empty one of a file
    /// without a caption; the text as it shows here; and what it answers.
    fn compose(
        &self,
        to: &BareJid,
        id: &str,
        text: String,
        reply_to: Option<String>,
        thread: Option<String>,
        mentions: &[Member],
    ) -> Result<(Draft, Text, Option<ReplyRef>)> {
        let mut stanza = self.stanza_with_id(to, id);
        let Written {
            wire,
            spoiler,
            shown,
        } = Written::new(text);
        let mut body = wire;
        let in_thread = thread.map(|root| self.in_thread(to, &root)).transpose()?;
        let answers = in_thread.as_ref().and_then(|t| t.answers.clone());
        stanza.thread = in_thread.map(|t| t.thread);
        // A place has to be its address only, and what it answers in a new
        // thread is right above it.
        let quotes = !body.is_empty() && caelum_core::Location::from_uri(&body).is_none();
        // The length of the quote in front, in characters.
        let mut quote_length = 0;
        // A reply names its original and quotes it for clients without
        // XEP-0461, marking the quote as fallback (XEP-0428).
        let reply = match reply_to.or(answers) {
            Some(original) => {
                let (element, reply) = self.reply_to(to, &original)?;
                stanza.payloads.push(element);
                // The body of a file alone has to be its link only.
                if quotes {
                    let quote = quote_fallback(reply.quote.as_deref().unwrap_or_default());
                    quote_length = quote.chars().count();
                    body.insert_str(0, &quote);
                    stanza.payloads.push(
                        Element::builder("fallback", NS_FALLBACK)
                            .attr(xml_ncname!("for").into(), NS_REPLY)
                            .append(
                                Element::builder("body", NS_FALLBACK)
                                    .attr(xml_ncname!("start").into(), "0")
                                    .attr(xml_ncname!("end").into(), quote_length.to_string())
                                    .build(),
                            )
                            .build(),
                    );
                }
                Some(reply)
            }
            None => None,
        };
        stanza.payloads.extend(spoiler);
        if let Some(room) = self.rooms.get(to) {
            stanza
                .payloads
                .extend(mention::elements(&body, quote_length, mentions, &room.ids));
        }
        Ok((Draft { stanza, body }, shown, reply))
    }

    async fn send_text(
        &mut self,
        to: BareJid,
        body: String,
        reply_to: Option<String>,
        thread: Option<String>,
        mentions: &[Member],
    ) -> Result<()> {
        self.require_sendable(&to)?;
        let group = self.rooms.contains_key(&to);
        let id = self.next_id("msg");
        let (draft, shown, reply) = self.compose(&to, &id, body, reply_to, thread, mentions)?;
        let Draft {
            mut stanza,
            body: wire_body,
        } = draft;
        let encrypted = self.encryption_enabled(&to);
        stanza.payloads.push(ChatState::Active.into());
        self.sent_states.insert(to.clone(), ChatState::Active);
        if !group {
            stanza.payloads.push(receipts::Request.into());
        }
        if self.wants_markers(&to) {
            stanza.payloads.push(Markable.into());
        }

        let own_sender = self.own_sender(&to);
        let mut echo = Message::text(id.clone(), own_sender.as_str(), shown.body, now_ms());
        echo.kind = shown.kind;
        echo.formatted = shown.formatted;
        echo.own = true;
        echo.state = MessageState::Sending;
        echo.encrypted = encrypted;
        if group {
            echo.sender_name = self.rooms[&to].nick.clone();
        }
        self.touch_conversation(&to, group, &echo, false, false);
        self.apply(Parsed {
            stanza_id: Some(id.clone()),
            reply,
            thread: stanza.thread.as_ref().map(|t| t.id.clone()),
            ..Parsed::own(to.clone(), group, echo, Action::New)
        });
        self.dispatch(to, id, stanza, wire_body, encrypted, None)
            .await
    }

    /// Sends "composing" or "paused" (XEP-0085) when it changes. Contacts
    /// that cannot see our presence and rooms not joined get nothing, and
    /// "paused" only follows "composing".
    async fn set_own_typing(&mut self, to: BareJid, typing: bool) -> Result<()> {
        if !self.online {
            return Ok(());
        }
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
        history.pages += 1;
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

    async fn on_mam_fin(
        &mut self,
        query_id: &str,
        payload: Option<Element>,
        from: Option<Jid>,
    ) -> Result<()> {
        let Some(query) = self.mam_queries.remove(query_id) else {
            return Ok(());
        };
        self.save_omemo_history();
        let from_archive = from
            .map(|f| f.to_bare())
            .unwrap_or_else(|| self.own.clone());
        if from_archive != query.archive {
            return Ok(());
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
        self.archive_answered(&query.conversation).await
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
        // The user is not to wait for this to learn of a lost connection.
        let removing = self.account.removing();
        let dropped = |error: Option<&ReceivedStreamError>| {
            if removing {
                return;
            }
            self.drops_told += 1;
            self.online = false;
            if let Some(event) = connection_lost(error, self.ever_online) {
                self.ctx.events.send(event);
            }
        };
        caelum_core::rt::time::timeout(SEND_TIMEOUT, self.client.send_stanza(stanza, dropped))
            .await
            .map_err(|_| anyhow!("timed out sending to server"))??;
        Ok(())
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        // Another device may send at the same moment, and of two messages
        // with the same id one is taken for a copy.
        let mut random = [0u8; 8];
        let _ = getrandom::fill(&mut random);
        format!(
            "vireo-{prefix}-{:x}-{}-{:016x}",
            now_ms(),
            self.counter,
            u64::from_le_bytes(random)
        )
    }
}

/// What to tell the user when the connection dropped, or the server ended the
/// stream with an error. Without one, sign-in failures say it better.
fn connection_lost(error: Option<&ReceivedStreamError>, ever_online: bool) -> Option<BackendEvent> {
    let reason = match error {
        Some(error) => {
            log::warn!("xmpp: {error}");
            stream_error_reason(error)
        }
        None if ever_online => "connection lost; reconnecting".to_owned(),
        None => return None,
    };
    Some(BackendEvent::Disconnected(reason))
}

/// What to tell the user when the server ended the stream with an error.
fn stream_error_reason(error: &ReceivedStreamError) -> String {
    let error = &error.0;
    // The stream stays down: reconnecting would push the other connection
    // off in turn (see the patched tokio-xmpp).
    if error.condition == tokio_xmpp::parsers::stream_error::DefinedCondition::Conflict {
        return "another connection took over this session, perhaps Vireo running \
                elsewhere with the same data; restart Vireo to connect again"
            .into();
    }
    let text = error
        .get_best_text(vec!["en"])
        .map_or_else(|| error.condition.to_string(), |(_, text)| text.clone());
    format!("the server closed the connection ({text}); reconnecting")
}

fn connect(
    own: &BareJid,
    resource: &str,
    server: &str,
    password: &str,
    sasl2: SignIn,
    saved: Option<connection::SavedStream>,
) -> Result<(Connection, mpsc::UnboundedReceiver<Attempt>)> {
    set_tls_config();
    let (connector, attempts) = ReportingConnector::new(server)?;
    let jid = own.with_resource_str(resource)?;
    let told = connector.attempts();
    let sasl2 = Sasl2::new(
        sasl2.client,
        "Vireo".to_owned(),
        sasl2.may_bind,
        sasl2.token,
        Arc::new(move |token| {
            let _ = told.send(Attempt::Token(token.cloned()));
        }),
    );
    let client = Connection::new(jid.into(), password.to_owned(), sasl2, connector, saved);
    Ok((client, attempts))
}

/// What signing in with SASL2 (XEP-0388) takes besides the password.
struct SignIn {
    client: UserAgent,
    /// Whether to bind with Bind 2 (XEP-0386).
    may_bind: Arc<AtomicBool>,
    /// Used instead of the password (XEP-0484).
    token: Option<FastToken>,
}

fn sasl2(ctx: &BackendContext, catch_up: &CatchUp) -> SignIn {
    let client = Element::builder("user-agent", ns::SASL2)
        .attr(xml_ncname!("id").into(), hibernate::client_id(&ctx.account))
        .append(
            Element::builder("software", ns::SASL2)
                .append("Vireo")
                .build(),
        )
        .build();
    let token = match ctx.mode {
        StartMode::Restore => ctx.storage.secret(&ctx.account, secret_keys::XMPP_TOKEN),
        StartMode::Login(_) | StartMode::QrLogin(_) => None,
    };
    SignIn {
        client: UserAgent::try_from(client).expect("a user agent with an id"),
        may_bind: catch_up.may_bind(),
        token: token.and_then(|t| {
            let (mechanism, token) = t.split_once(' ')?;
            Some(FastToken {
                mechanism: mechanism.to_owned(),
                token: token.to_owned(),
            })
        }),
    }
}

/// Sets what XMPP connections trust. The browser makes its own connections, and checks them itself.
#[cfg(target_family = "wasm")]
fn set_tls_config() {}

/// Sets what XMPP connections trust, as reqwest does for HTTP: the
/// certificate authorities the platform gives, where it gives them
/// (Android), or else the platform's verifier. Once per process.
#[cfg(not(target_family = "wasm"))]
fn set_tls_config() {
    static SET: std::sync::Once = std::sync::Once::new();
    SET.call_once(|| {
        let config = match caelum_core::tls::client_config() {
            Some(config) => config,
            #[cfg(not(target_os = "android"))]
            None => {
                use rustls_platform_verifier::ConfigVerifierExt as _;
                use tokio_xmpp::rustls::ClientConfig;
                match ClientConfig::with_platform_verifier() {
                    Ok(config) => config,
                    Err(e) => {
                        log::error!("no platform certificate verifier: {e}");
                        return;
                    }
                }
            }
            // Its verifier needs Java set up that Vireo leaves out.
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

/// The kind of client this is, among those of XEP-0030's registry.
const CLIENT_TYPE: &str = if cfg!(target_os = "android") {
    "phone"
} else {
    "pc"
};

/// Service Discovery (XEP-0030) info about this client.
fn disco_info(node: Option<String>) -> DiscoInfoResult {
    DiscoInfoResult {
        node,
        identities: vec![Identity::new("client", CLIENT_TYPE, "en", "Vireo")],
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
            sharing::NS_SHARING,
            sharing::NS_ENCRYPTED,
            stickers::NS_STICKERS,
            spoiler::NS_SPOILER,
            mention::NS_MENTIONS,
            mention::NS_MENTIONS_CHANNEL,
            mention::NS_REFERENCE,
            omemo::DEVICE_LIST_NOTIFY,
            omemo::DEVICE_LIST_NOTIFY_2,
            muc::BOOKMARKS_NOTIFY,
            avatar::METADATA_NOTIFY,
            mds::NOTIFY,
            contact_notify::NOTIFY,
            nick::NOTIFY,
        ]
        .into_iter()
        .chain(calls::FEATURES)
        .map(String::from)
        .collect(),
        extensions: vec![],
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caelum_core::{AccountId, LoginRequest, Protocol, StartMode, Storage, account_channels};

    use caelum_core::ConversationCommand;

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
            qr: false,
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

    pub(crate) fn test_session() -> (
        tempfile::TempDir,
        Session,
        async_channel::Receiver<(AccountId, BackendEvent)>,
    ) {
        // The storage holds XMPP accounts only for Vireo.
        caelum_core::start_app(&caelum_core::VIREO, BACKEND);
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
            false,
        );
        loop {
            match tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap()
                .1
            {
                BackendEvent::Media(MediaEvent::Saved(_)) => break,
                BackendEvent::Media(MediaEvent::SaveFailed { error, .. }) => panic!("{error}"),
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
            false,
        );
        let mut unread = None;
        while let Ok((_, event)) = rx.try_recv() {
            if let BackendEvent::Room(RoomEvent::ConversationUpserted(c)) = event {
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
        let cmd = BackendCommand::Conversation(ConversationCommand::ReplyToNotification {
            conversation: ConversationId(peer.to_string()),
            thread: None,
            body: "Hi".into(),
        });
        tokio::time::timeout(Duration::from_secs(1), s.handle(cmd))
            .await
            .unwrap()
            .unwrap();
        let mut states = vec![];
        while let Ok((_, event)) = rx.try_recv() {
            if let BackendEvent::Timeline(TimelineEvent::MessagesUpserted { messages, .. }) = event
            {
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
        session
            .notify_message(&peer, false, &incoming, None, false)
            .await
            .unwrap();
        session.answers.roster_ready = true;
        let error = session
            .answer_notification(peer, Some("reply".into()))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("OMEMO"));
        assert!(
            !std::iter::from_fn(|| rx.try_recv().ok()).any(|(_, event)| matches!(
                event,
                BackendEvent::Timeline(TimelineEvent::MessagesUpserted { .. })
            ))
        );
    }

    #[tokio::test]
    async fn deleting_latest_message_updates_preview() {
        let (_dir, mut s, _rx) = test_session();
        let to = BareJid::new("bo@example.org").unwrap();
        let mut m = Message::text("msg-1", s.own_sender(&to), "old text", 1);
        m.own = true;
        s.touch_conversation(&to, false, &m, false, false);
        s.apply(Parsed {
            stanza_id: Some("msg-1".into()),
            ..Parsed::own(to.clone(), false, m, Action::New)
        });
        s.apply_own(
            &to,
            Action::Retraction {
                target: "msg-1".into(),
            },
            None,
        );
        assert_eq!(
            s.timelines.get(&to, "msg-1").unwrap().kind,
            caelum_core::MessageKind::Redacted
        );
        assert_ne!(
            s.roster[&to].last_message.as_deref(),
            Some("old text"),
            "sidebar still contains deleted message"
        );
    }
}
