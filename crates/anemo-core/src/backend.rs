//! The bridge between the UI thread and protocol backends.
//!
//! GPUI drives its own executor on the UI thread, while matrix-sdk and
//! tokio-xmpp need a tokio runtime. Each account runs as one task on a shared
//! multi-thread tokio [`Runtime`]. The UI sends [`BackendCommand`]s over a
//! per-account channel and reads [`BackendEvent`]s, tagged with the account,
//! from a single shared channel.

use std::future::Future;

use async_channel::{Receiver, Sender};

use crate::model::{
    AccountId, Conversation, ConversationDetails, ConversationId, ConversationSecurity,
    EncryptionStatus, IdentityChange, ImagePack, KeyTrust, Member, Message, MessageState,
    Notification, NotifyLevel, PushEndpoint, ResetAuth, SignInCode, VerificationPeer,
    VerificationStage,
};
use crate::storage::Storage;

/// Something a backend reports to the UI.
#[derive(Debug, Clone)]
pub enum BackendEvent {
    /// Connecting or syncing; `status` is a short human-readable line.
    Status(String),
    /// Logged in. `user_id` is the protocol-level id (MXID or bare JID).
    LoggedIn {
        user_id: String,
    },
    /// Login failed; the backend task has ended.
    LoginFailed(String),
    /// Sign-in continues on this web page, which the UI opens in the
    /// browser. The backend waits until the browser returns.
    ContinueInBrowser(String),
    /// Sign-in continues on another device, where the user enters this
    /// code. The backend waits until they approve or decline.
    SignInCode(SignInCode),
    /// Who the verification whose stages follow is with.
    VerificationWith(VerificationPeer),
    /// The connection dropped; the backend keeps retrying.
    Disconnected(String),
    /// Replace the whole conversation list.
    ConversationsReset(Vec<Conversation>),
    /// Insert or update one conversation.
    ConversationUpserted(Conversation),
    ConversationRemoved(ConversationId),
    /// A conversation the user asked for is ready: a contact added, a
    /// direct chat started, a room joined or an invitation accepted. The UI
    /// opens it once it is listed.
    ConversationReady(ConversationId),
    /// Replace a conversation's timeline, already in display order.
    TimelineReset {
        conversation: ConversationId,
        messages: Vec<Message>,
    },
    /// Insert or update messages by id.
    MessagesUpserted {
        conversation: ConversationId,
        messages: Vec<Message>,
    },
    /// The recipient confirmed an own message. `Read` also covers every own
    /// message before it, as chat markers and read receipts do.
    Receipt {
        conversation: ConversationId,
        message_id: String,
        state: MessageState,
    },
    /// Who is typing in a conversation now, by display name; empty when
    /// nobody is.
    Typing {
        conversation: ConversationId,
        users: Vec<String>,
    },
    /// The content of a message's attachment, as `FetchMedia` asked.
    Media {
        conversation: ConversationId,
        message_id: String,
        thumbnail: bool,
        /// The content is the whole file, not a smaller copy, even where a
        /// thumbnail was asked for (XMPP has none, and Matrix animations
        /// come whole).
        whole: bool,
        result: Result<std::sync::Arc<Vec<u8>>, String>,
    },
    /// How far the download of a message's attachment has come, while
    /// `FetchMedia` loads it at full size or `SaveMedia` saves it. `total`
    /// is the size in bytes, where the server tells it.
    DownloadProgress {
        conversation: ConversationId,
        message_id: String,
        received: u64,
        total: Option<u64>,
    },
    /// A Matrix history request finished without reaching the start.
    HistoryPageFinished {
        conversation: ConversationId,
        thread: Option<String>,
        error: Option<String>,
    },
    /// No older history exists for this conversation.
    HistoryExhausted(ConversationId),
    /// All pages loaded so far, including updates to existing entries.
    ThreadList {
        conversation: ConversationId,
        entries: Vec<crate::model::ThreadEntry>,
        more: bool,
        error: Option<String>,
    },
    /// Replace the open thread's timeline, its first message first.
    ThreadReset {
        conversation: ConversationId,
        /// The thread's first message, as `OpenThread` gave it.
        root: String,
        messages: Vec<Message>,
    },
    /// The open thread's timeline holds all of it.
    ThreadExhausted {
        conversation: ConversationId,
        root: String,
    },
    /// A non-fatal error worth showing to the user.
    Error(String),
    /// This device's encryption state changed (Matrix).
    Encryption(EncryptionStatus),
    /// A device verification started, moved on, or ended (Matrix).
    Verification(VerificationStage),
    /// The existing device’s side of a Matrix QR sign-in.
    LoginGrant(crate::model::LoginGrant),
    /// The session uses Matrix OAuth and can offer sign-in to another device.
    CanGrantLogin,
    /// Recovery was set up. Show this key once so the user can save it.
    RecoveryKey(String),
    /// The recovery key unlocked secret storage.
    RecoveryUnlocked,
    /// Unlocking with a recovery key, or setting up or resetting recovery,
    /// failed.
    RecoveryFailed(String),
    /// Resetting the user's encryption needs this first; answer with
    /// `ResetRecovery` (Matrix).
    ResetNeeds(ResetAuth),
    /// People in an open conversation whose identity changed, replacing
    /// the earlier list for it (Matrix).
    IdentityChanges {
        conversation: ConversationId,
        changes: Vec<IdentityChange>,
    },
    /// A conversation's end-to-end encryption changed (XMPP OMEMO), or was
    /// asked for by opening it.
    Security(ConversationSecurity),
    /// The open conversation's details: topic, and what the user may
    /// change.
    Details(ConversationDetails),
    /// A file `SaveMedia` asked for is saved at this path.
    Saved(std::path::PathBuf),
    /// The file `SaveMedia` asked for at this path could not be saved.
    SaveFailed {
        path: std::path::PathBuf,
        error: String,
    },
    /// The answer to `FindMembers`: the best few matches, without the user.
    MemberMatches {
        conversation: ConversationId,
        query: String,
        members: Vec<Member>,
    },
    /// The answer to `ListMembers`: everyone in a group conversation, the
    /// user included, by name.
    Members {
        conversation: ConversationId,
        members: Vec<Member>,
    },
    /// Something to tell the user about, as the account's notification
    /// settings decide. The UI shows it unless the conversation is in front.
    Notify(Notification),
    /// The public key the account's push app server signs pushes with
    /// (VAPID, base64url), for the platform to give its push distributor,
    /// or `None` if it signs none. Only XMPP accounts have one: Matrix push
    /// gateways do not sign.
    PushKey(Option<String>),
    /// The content of a picture `FetchAvatar` or `FetchImage` asked for,
    /// by its key.
    Avatar {
        key: String,
        result: Result<std::sync::Arc<Vec<u8>>, String>,
    },
    /// The account's own picture, by its key, or none.
    OwnAvatar(Option<String>),
    /// The name the account shows to others, or none.
    OwnName(Option<String>),
    /// The spaces the user joined, replacing the earlier list (Matrix).
    Spaces(Vec<crate::model::Space>),
    /// The rooms of a space, as `ListSpaceRooms` asked: all pages loaded so
    /// far.
    SpaceRooms {
        space: ConversationId,
        rooms: Vec<crate::model::SpaceChild>,
        /// More pages can be loaded.
        more: bool,
        error: Option<String>,
    },
    /// The answer to `Search`: matching messages, newest first.
    SearchResults {
        conversation: ConversationId,
        query: String,
        messages: Vec<Message>,
        /// Said about how far the search went, such as that only the
        /// messages loaded on this device were searched.
        note: Option<String>,
        error: Option<String>,
    },
    /// What a link in a message points at, as `FetchLinkPreview` asked.
    LinkPreview {
        conversation: ConversationId,
        url: String,
        result: crate::model::LinkPreviewResult,
    },
    /// The pinned messages of an open room, in the order pinned, as far as
    /// they loaded (Matrix).
    Pinned {
        conversation: ConversationId,
        messages: Vec<Message>,
    },
    /// Rooms in a server's public directory, as `ListPublicRooms` asked:
    /// all pages loaded so far.
    PublicRooms {
        /// The server whose directory it is; `None` for the account's own.
        server: Option<String>,
        query: String,
        rooms: Vec<crate::model::SpaceChild>,
        more: bool,
        error: Option<String>,
    },
    /// People in the user directory matching `query`, as `SearchUsers`
    /// asked.
    UserMatches {
        query: String,
        users: Vec<Member>,
        error: Option<String>,
    },
    /// The account's sessions, this device's first, answering
    /// `ListDevices`.
    Devices(Result<Vec<crate::model::Device>, String>),
    /// Signing out other sessions needs this first; send
    /// `SignOutDevices` again with the password, or finish in the browser.
    SignOutNeeds(ResetAuth),
    /// People whose messages and invitations the user does not see.
    IgnoredUsers(Vec<String>),
    /// The answer to `ListMutualRooms`: the rooms the user shares with
    /// this person, or `None` where the server can't tell.
    MutualRooms {
        user: String,
        rooms: Option<Vec<ConversationId>>,
    },
    /// The answer to `ListImagePacks`.
    ImagePacks {
        conversation: ConversationId,
        packs: Vec<ImagePack>,
    },
    /// The availability the user set, once known.
    OwnPresence(crate::model::OwnPresence),
    /// Whether read receipts are private (`m.read.private`): others do not
    /// see how far the user read.
    PrivateReceipts(bool),
    /// Something the user asked for was done, worth a short notice.
    Done(String),
    /// How the account's password and the account itself are managed:
    /// `Some(url)` for an account managed on its server's web page (Matrix
    /// OAuth 2.0), where Anemo opens it; `None` when Anemo does it.
    AccountPage(Option<String>),
    /// Open this page of the account's server for the user, which finishes
    /// what they asked for there.
    OpenPage(String),
    /// The answer to `ChangePassword`.
    PasswordChanged(Result<(), String>),
    /// `DeleteAccount` failed; on success the account logs out instead.
    DeleteFailed(String),
    /// The account logged out; the backend task has ended.
    LoggedOut,
}

/// Something the UI asks a backend to do.
#[derive(Debug, Clone)]
pub enum BackendCommand {
    /// Start live updates of a conversation's timeline.
    OpenConversation(ConversationId),
    /// Stop live updates; the backend may free resources.
    CloseConversation(ConversationId),
    SendText {
        conversation: ConversationId,
        body: String,
        /// Id of the message this one replies to.
        reply_to: Option<String>,
        /// Members the text mentions by name, to notify them where the
        /// protocol marks mentions (Matrix `m.mentions`). XMPP rooms go by
        /// the nickname in the text.
        mentions: Vec<Member>,
        /// The open thread to send it in: its first message's id.
        thread: Option<String>,
    },
    /// Members of a group conversation whose name or address contains
    /// `query`, ignoring case, to mention one; answered by `MemberMatches`.
    FindMembers {
        conversation: ConversationId,
        query: String,
    },
    /// Everyone in a group conversation, for its details; answered by
    /// `Members`.
    ListMembers(ConversationId),
    /// Add the user's reaction `key` to a message, or remove it if present.
    ToggleReaction {
        conversation: ConversationId,
        message_id: String,
        key: String,
    },
    /// Upload a file and send it as a message.
    SendFile {
        conversation: ConversationId,
        path: std::path::PathBuf,
        /// As for `SendText`.
        thread: Option<String>,
    },
    /// Upload a recorded voice message and send it, with how long it lasts
    /// and its waveform (values up to [`crate::model::WAVEFORM_MAX`]).
    SendVoice {
        conversation: ConversationId,
        path: std::path::PathBuf,
        duration_ms: u64,
        waveform: Vec<u16>,
        /// As for `SendText`.
        thread: Option<String>,
    },
    /// Load a message's attachment, answered by `Media`. With `thumbnail`,
    /// a smaller version will do if the protocol offers one.
    FetchMedia {
        conversation: ConversationId,
        message_id: String,
        thumbnail: bool,
    },
    /// Load a picture: a conversation's, a sender's or the account's own,
    /// by its key; answered by `Avatar`.
    FetchAvatar(String),
    /// Load a custom emoji or sticker by its key, whole rather than cropped
    /// to a square; answered by `Avatar`.
    FetchImage(String),
    /// Vote in a poll, replacing the user's earlier vote (Matrix).
    VotePoll {
        conversation: ConversationId,
        message_id: String,
        /// The ids of the answers chosen.
        answers: Vec<String>,
    },
    /// End a poll the user started (Matrix).
    EndPoll {
        conversation: ConversationId,
        message_id: String,
    },
    /// List the rooms of a space the user joined, or load more of them;
    /// answered by `SpaceRooms`. `Join` joins one (Matrix).
    ListSpaceRooms {
        space: ConversationId,
        more: bool,
    },
    /// Messages in a conversation that contain `query`, ignoring case;
    /// answered by `SearchResults`.
    Search {
        conversation: ConversationId,
        query: String,
    },
    /// What a link in a message of the conversation points at, answered
    /// by `LinkPreview`. Without `asked`, the backend answers `AskFirst`
    /// where fetching it would tell someone not trusted about the user.
    FetchLinkPreview {
        conversation: ConversationId,
        url: String,
        asked: bool,
    },
    /// Download a message's attachment to a file.
    SaveMedia {
        conversation: ConversationId,
        message_id: String,
        path: std::path::PathBuf,
    },
    /// Turn end-to-end encryption of a conversation on or off (XMPP OMEMO).
    /// A Matrix room can only have it turned on, for good.
    SetEncryption {
        conversation: ConversationId,
        enabled: bool,
    },
    /// Choose what in a conversation notifies the user.
    SetNotify {
        conversation: ConversationId,
        level: NotifyLevel,
    },
    /// Trust or distrust one device's key (XMPP OMEMO).
    SetKeyTrust {
        conversation: ConversationId,
        owner: String,
        device: String,
        trust: KeyTrust,
    },
    /// Replace the text of an own message.
    EditMessage {
        conversation: ConversationId,
        message_id: String,
        body: String,
    },
    /// Delete a message for everyone: an own one, or someone else's where
    /// `RoomSettings::can_delete_others` lets the user.
    DeleteMessage {
        conversation: ConversationId,
        message_id: String,
    },
    /// Send a copy of a message, its text or its attachment, to another
    /// conversation of the same account. It goes as the user's own new
    /// message, without the reply, thread or mentions of the original.
    Forward {
        conversation: ConversationId,
        message_id: String,
        to: ConversationId,
    },
    /// Tell the conversation the user started or stopped typing.
    SetTyping {
        conversation: ConversationId,
        typing: bool,
    },
    LoadOlder(ConversationId),
    /// Mark the conversation read, and its open thread if there is one.
    MarkRead(ConversationId),
    /// Mark what a notification was about read from the notification
    /// itself: the conversation, or the thread `thread` starts, whether or
    /// not it is open.
    MarkNotificationRead {
        conversation: ConversationId,
        thread: Option<String>,
    },
    /// Answer a notification from the notification itself: send `body` to
    /// the conversation, or in the thread `thread` starts, whether or not it
    /// is open, and mark what it answers read.
    ReplyToNotification {
        conversation: ConversationId,
        thread: Option<String>,
        body: String,
    },
    /// Start or paginate the thread list of the open room.
    ListThreads {
        conversation: ConversationId,
        more: bool,
    },
    CloseThreadList(ConversationId),
    /// Show the thread a message starts, or would start, answered by
    /// `ThreadReset`. A conversation has one thread open at a time;
    /// commands about one of its messages also find them there.
    OpenThread {
        conversation: ConversationId,
        /// The Matrix event ID of the thread root, even outside the loaded timeline.
        root: String,
    },
    CloseThread(ConversationId),
    /// Load earlier replies of the open thread, answered by
    /// `ThreadExhausted` once its first message is there.
    LoadOlderInThread(ConversationId),
    /// Join a Matrix room (id or alias) or an XMPP MUC (bare JID).
    Join(String),
    /// Add a contact by address, asking to see their presence (XMPP), or
    /// start a direct chat with a user, reusing one there is (Matrix).
    AddContact(String),
    /// Accept or decline a contact's request to add the user (XMPP).
    /// Accepting also asks to add them back.
    AnswerContactRequest {
        conversation: ConversationId,
        accept: bool,
    },
    /// Verify another person by comparing emojis, from a direct chat with
    /// them (Matrix user ID).
    VerifyUser(String),
    /// Accept that a person verified earlier changed their identity, and
    /// treat them as unverified (Matrix user ID).
    WithdrawVerification(String),
    /// Accept that a person's identity changed, when they were not
    /// verified (Matrix user ID).
    AcceptIdentity(String),
    /// Create a group chat and invite people to it; answered by
    /// `ConversationReady` once it is set up. A `private` one is for its
    /// members only, and encrypted.
    CreateRoom {
        name: String,
        private: bool,
        invite: Vec<String>,
    },
    /// Invite someone to a group conversation, by address.
    Invite {
        conversation: ConversationId,
        address: String,
    },
    /// Rename a room, or a contact in the roster (XMPP).
    Rename {
        conversation: ConversationId,
        name: String,
    },
    /// Change the user's nickname in an XMPP room.
    SetNickname {
        conversation: ConversationId,
        nickname: String,
    },
    /// Set a room's topic (XMPP: its subject); empty clears it.
    SetTopic {
        conversation: ConversationId,
        topic: String,
    },
    /// Remove a contact from the roster, which ends presence subscriptions
    /// both ways (XMPP).
    RemoveContact(ConversationId),
    /// Join a conversation the user was invited to, or decline.
    AnswerInvite {
        conversation: ConversationId,
        accept: bool,
    },
    /// Leave a group conversation, and stop joining it on other devices
    /// (XMPP bookmarks).
    LeaveConversation(ConversationId),
    /// Unlock secret storage with a recovery key or passphrase, which also
    /// verifies this device (Matrix).
    Recover(String),
    /// Set up recovery; answered by `RecoveryKey` or `RecoveryFailed` (Matrix).
    EnableRecovery,
    /// Make a new recovery key for a lost one; answered by `RecoveryKey`,
    /// `ResetNeeds` (then send this again, with the password if asked) or
    /// `RecoveryFailed`. On a verified device only the key changes; on an
    /// unverified one the user's whole encryption identity is reset, and
    /// messages only the old one could read are lost (Matrix).
    ResetRecovery {
        password: Option<String>,
    },
    /// Ask the user's other devices to verify this one (Matrix).
    StartVerification,
    /// Accept an incoming verification request (Matrix).
    AcceptVerification,
    /// The user compared the emojis, or checked the other device after it
    /// scanned the QR code: `true` if they match (Matrix).
    ConfirmVerification(bool),
    /// Compare emojis instead of scanning the QR code (Matrix).
    VerifyWithEmojis,
    /// The QR code the other side of the verification shows, as this
    /// device's camera read it (Matrix).
    ScannedQr(Vec<u8>),
    /// Show a sign-in code, check the digits, or continue after browser consent.
    GrantLogin(crate::model::GrantAction),
    /// Decline or abandon the current verification (Matrix).
    CancelVerification,
    /// Log out on the server and delete local data and secrets.
    Logout,
    /// Stop the task but keep the session for the next start.
    Shutdown,
    /// The app came to the front, or went to the background (on desktop,
    /// its window lost focus). Meanwhile the server may hold back what is
    /// not urgent, such as presence and typing (XMPP Client State
    /// Indication); messages still come at once.
    SetInForeground(bool),
    /// Have the server wake this device through this UnifiedPush endpoint
    /// when something notifies, or stop with `None`.
    SetPush(Option<PushEndpoint>),
    /// A push for this account arrived with this content while the app ran
    /// in the background: notify what it is about.
    Pushed(Vec<u8>),
    /// Change the name the account shows to others; answered by `OwnName`.
    SetDisplayName(String),
    /// Set the account's picture from an image file, or remove it with
    /// `None`; answered by `OwnAvatar`.
    SetOwnAvatar(Option<std::path::PathBuf>),
    /// Set a room's picture from an image file, or remove it with `None`.
    SetRoomAvatar {
        conversation: ConversationId,
        path: Option<std::path::PathBuf>,
    },
    /// Change the account's password; answered by `PasswordChanged`, or
    /// by `OpenPage` for an account managed on its server's page.
    ChangePassword {
        current: String,
        new: String,
    },
    /// Close the account on its server for good, which then logs out;
    /// answered by `DeleteFailed` if it could not, or by `OpenPage` for an
    /// account managed on its server's page.
    DeleteAccount {
        password: String,
    },
    /// Set the user's availability and status message.
    SetPresence(crate::model::OwnPresence),
    /// List the account's sessions; answered by `Devices`.
    ListDevices,
    RenameDevice {
        device: String,
        name: String,
    },
    /// Sign other sessions out; may be answered by `SignOutNeeds`, then
    /// `Devices`.
    SignOutDevices {
        devices: Vec<String>,
        password: Option<String>,
    },
    /// Stop or start seeing someone's messages and invitations.
    SetIgnored {
        user: String,
        ignored: bool,
    },
    /// Tell the server's administrators about a message, room or user.
    Report {
        target: crate::model::ReportTarget,
        reason: String,
    },
    /// Keep read receipts to the user's own devices, or show them to all.
    SetPrivateReceipts(bool),
    /// Mark a conversation unread to come back to it, or clear the mark.
    SetMarkedUnread {
        conversation: ConversationId,
        unread: bool,
    },
    /// Put a conversation in a group, or take it out.
    SetTag {
        conversation: ConversationId,
        tag: crate::model::ConversationTag,
        on: bool,
    },
    /// Pin a message in its room, or unpin it (Matrix event ID).
    SetPinned {
        conversation: ConversationId,
        event_id: String,
        pinned: bool,
    },
    /// List the rooms in a server's public directory, or load more of
    /// them; answered by `PublicRooms`. `Join` joins one.
    ListPublicRooms {
        server: Option<String>,
        query: String,
        more: bool,
    },
    /// Look people up in the user directory; answered by `UserMatches`.
    SearchUsers(String),
    /// The rooms the user shares with a person (Matrix user ID); answered
    /// by `MutualRooms`.
    ListMutualRooms(String),
    /// The custom emoji and stickers that can be used in a conversation;
    /// answered by `ImagePacks`.
    ListImagePacks(ConversationId),
    /// Send a sticker from one of the conversation's image packs.
    SendSticker {
        conversation: ConversationId,
        /// The pack's id and the sticker's shortcode in it.
        pack: String,
        shortcode: String,
        /// As for `SendText`.
        thread: Option<String>,
    },
    /// Remove someone from a room. They may join again.
    Kick {
        conversation: ConversationId,
        user: String,
        reason: Option<String>,
    },
    /// Remove someone from a room and keep them out.
    Ban {
        conversation: ConversationId,
        user: String,
        reason: Option<String>,
    },
    Unban {
        conversation: ConversationId,
        user: String,
    },
    /// Give someone a power level in a room.
    SetPowerLevel {
        conversation: ConversationId,
        user: String,
        level: i64,
    },
    SetJoinRule {
        conversation: ConversationId,
        rule: crate::model::JoinRule,
    },
    SetHistoryVisibility {
        conversation: ConversationId,
        visibility: crate::model::HistoryVisibility,
    },
    /// List a room in the homeserver's public directory, or take it out.
    SetPublished {
        conversation: ConversationId,
        published: bool,
    },
    /// Make an address for a room, such as `#room:example.org`. The first
    /// becomes its main address.
    AddAlias {
        conversation: ConversationId,
        alias: String,
    },
    RemoveAlias {
        conversation: ConversationId,
        alias: String,
    },
    /// Make one of a room's addresses its main one.
    SetMainAlias {
        conversation: ConversationId,
        alias: String,
    },
    /// Replace a room with a new one on the server's preferred room
    /// version; answered by `ConversationReady` for the new room.
    UpgradeRoom(ConversationId),
    /// Go to the room that replaced this one, joining it if need be;
    /// answered by `ConversationReady`.
    OpenSuccessor(ConversationId),
}

/// How a backend task should start.
#[derive(Debug, Clone)]
pub enum StartMode {
    /// Fresh login with credentials.
    Login(crate::model::LoginRequest),
    /// Matrix MSC4108 code from an already signed-in device.
    QrLogin(Vec<u8>),
    /// Restore the stored session of an existing account.
    Restore,
}

/// Sends events for one account into the shared UI channel.
#[derive(Clone)]
pub struct EventSink {
    account: AccountId,
    tx: Sender<(AccountId, BackendEvent)>,
}

impl EventSink {
    pub fn new(account: AccountId, tx: Sender<(AccountId, BackendEvent)>) -> Self {
        Self { account, tx }
    }

    /// Sends an event. Returns `false` if the UI side has gone away, which
    /// means the backend should stop.
    pub fn send(&self, event: BackendEvent) -> bool {
        self.tx.try_send((self.account.clone(), event)).is_ok()
    }

    pub fn error(&self, message: impl std::fmt::Display) -> bool {
        self.send(BackendEvent::Error(message.to_string()))
    }
}

/// Everything a backend task receives when it starts.
pub struct BackendContext {
    pub account: AccountId,
    pub mode: StartMode,
    pub commands: Receiver<BackendCommand>,
    pub events: EventSink,
    pub storage: Storage,
    /// The platform can scan QR codes with a camera, so verifications may
    /// offer to scan the other side's code.
    pub can_scan_qr: bool,
}

/// Owns the tokio runtime all backends run on. In the browser, backends
/// run on its event loop instead, through [`crate::rt`].
pub struct Runtime {
    #[cfg(not(target_family = "wasm"))]
    runtime: tokio::runtime::Runtime,
}

#[cfg(not(target_family = "wasm"))]
impl Runtime {
    pub fn new() -> std::io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("anemo-net")
            .enable_all()
            .build()?;
        Ok(Self { runtime })
    }

    pub fn spawn<F>(&self, future: F) -> BackendTask
    where
        F: Future<Output = ()> + Send + 'static,
    {
        BackendTask(self.runtime.spawn(future))
    }

    pub fn handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle().clone()
    }

    /// Runs a future to completion on this thread, which must not be one of
    /// the runtime's.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.block_on(future)
    }

    /// Stops the runtime, waiting up to `timeout` for blocking work, such as
    /// database writes, to finish.
    pub fn shutdown(self, timeout: std::time::Duration) {
        self.runtime.shutdown_timeout(timeout);
    }
}

#[cfg(target_family = "wasm")]
impl Runtime {
    pub fn new() -> std::io::Result<Self> {
        Ok(Self {})
    }

    pub fn spawn<F>(&self, future: F) -> BackendTask
    where
        F: Future<Output = ()> + 'static,
    {
        BackendTask(crate::rt::spawn(future))
    }

    /// Nothing waits in the browser: its tasks end with the page.
    pub fn shutdown(self, _timeout: std::time::Duration) {}
}

/// A task running on the [`Runtime`]. Dropping it leaves the task running.
pub struct BackendTask(crate::rt::JoinHandle<()>);

impl BackendTask {
    /// Resolves once the task has ended, by returning or by panicking. Any
    /// executor can await it.
    pub async fn finished(self) {
        if let Err(e) = self.0.await
            && e.is_panic()
        {
            log::error!("backend task panicked");
        }
    }
}

/// The UI side of one running account.
#[derive(Clone)]
pub struct AccountHandle {
    pub account: AccountId,
    commands: Sender<BackendCommand>,
}

impl AccountHandle {
    pub fn send(&self, command: BackendCommand) {
        if self.commands.try_send(command).is_err() {
            log::warn!("account {} backend is not running", self.account);
        }
    }
}

/// Creates the channels for one account and returns the UI handle plus the
/// context to pass to the backend task.
pub fn account_channels(
    account: AccountId,
    mode: StartMode,
    events: Sender<(AccountId, BackendEvent)>,
    storage: Storage,
) -> (AccountHandle, BackendContext) {
    let (cmd_tx, cmd_rx) = async_channel::unbounded();
    let handle = AccountHandle {
        account: account.clone(),
        commands: cmd_tx,
    };
    let ctx = BackendContext {
        events: EventSink::new(account.clone(), events),
        account,
        mode,
        commands: cmd_rx,
        storage,
        can_scan_qr: false,
    };
    (handle, ctx)
}
