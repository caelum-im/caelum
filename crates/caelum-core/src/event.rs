// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What backends report to the UI.

use crate::call::{
    CallDescription, CallEnd, CallId, CallKey, CallMember, IceCandidate, IceServer, IncomingCall,
    MediaRoom, Voucher,
};
use crate::model::*;

/// Something a backend reports to the UI.
#[derive(Debug, Clone)]
pub enum BackendEvent {
    /// The messages of conversations and threads.
    Timeline(TimelineEvent),
    /// The conversation list, and what is known about conversations.
    Room(RoomEvent),
    /// Attachments, pictures and what links point at.
    Media(MediaEvent),
    /// End-to-end encryption, verification and recovery.
    Encryption(EncryptionEvent),
    /// The user's account, its sessions and the people it knows.
    Account(AccountEvent),
    /// Voice and video calls.
    Call(CallEvent),
    /// Connecting or syncing; `status` is a short human-readable line.
    Status(String),
    /// Logged in. `user_id` is the protocol-level id (MXID or bare JID).
    LoggedIn { user_id: String },
    /// Login failed; the backend task has ended.
    LoginFailed(String),
    /// Sign-in continues on this web page, which the UI opens in the
    /// browser. The backend waits until the browser returns.
    ContinueInBrowser(String),
    /// Sign-in continues on another device, where the user enters this
    /// code. The backend waits until they approve or decline.
    SignInCode(SignInCode),
    /// Signing in with a QR code shown here moved on.
    SignInQr(SignInQr),
    /// The connection dropped; the backend keeps retrying.
    Disconnected(String),
    /// A non-fatal error worth showing to the user.
    Error(String),
    /// Something to tell the user about, as the account's notification
    /// settings decide. The UI shows it unless the conversation is in front.
    Notify(Notification),
    /// Something the user asked for was done, worth a short notice.
    Done(String),
    /// The account logged out; the backend task has ended.
    LoggedOut,
}

crate::backend::groups!(BackendEvent {
    Timeline(TimelineEvent),
    Room(RoomEvent),
    Media(MediaEvent),
    Encryption(EncryptionEvent),
    Account(AccountEvent),
    Call(CallEvent),
});

/// Voice and video calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEvent {
    /// Someone calls. It rings until `Ended`.
    Incoming(IncomingCall),
    /// The other side rings.
    Ringing(CallId),
    /// A call between two that this side started or accepted is to connect,
    /// with the help of these servers. The one who started it offers.
    Connect {
        call: CallId,
        servers: Vec<IceServer>,
    },
    /// What the other side offers or answers.
    Described {
        call: CallId,
        description: CallDescription,
    },
    /// More addresses of the other side.
    Candidates {
        call: CallId,
        candidates: Vec<IceCandidate>,
    },
    /// Whether the other side's microphone and camera are on, and whether
    /// they share a screen beside the camera's pictures. One that takes the
    /// camera's place counts as pictures.
    Sending {
        call: CallId,
        sound: bool,
        pictures: bool,
        screen: bool,
    },
    /// The other side's device can take a screen beside the camera's
    /// pictures ([`crate::SCREEN_STREAM`]).
    TakesScreen(CallId),
    /// What says who this side is connected to, where the protocol has keys
    /// that can.
    Vouched {
        call: CallId,
        by: Voucher,
    },
    /// A group call this side started or accepted goes through this server.
    Join {
        call: CallId,
        room: MediaRoom,
    },
    /// A key for a group call's media.
    Key {
        call: CallId,
        key: CallKey,
    },
    /// Who is in a group call the user is in.
    Members {
        call: CallId,
        members: Vec<CallMember>,
    },
    /// Who is in the call that goes on in a conversation, by name; nobody
    /// once it is over.
    Ongoing {
        conversation: ConversationId,
        names: Vec<String>,
    },
    Ended {
        call: CallId,
        reason: CallEnd,
    },
}

impl CallEvent {
    /// The call it is about, unless it is about a conversation.
    pub fn call(&self) -> Option<&CallId> {
        match self {
            Self::Incoming(call) => Some(&call.call),
            Self::Ringing(call)
            | Self::TakesScreen(call)
            | Self::Connect { call, .. }
            | Self::Described { call, .. }
            | Self::Candidates { call, .. }
            | Self::Sending { call, .. }
            | Self::Vouched { call, .. }
            | Self::Join { call, .. }
            | Self::Key { call, .. }
            | Self::Members { call, .. }
            | Self::Ended { call, .. } => Some(call),
            Self::Ongoing { .. } => None,
        }
    }
}

/// The messages of conversations and threads.
#[derive(Debug, Clone)]
pub enum TimelineEvent {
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
        entries: Vec<ThreadEntry>,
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
    /// Whether the user follows the open thread, whose replies then notify
    /// them. Never sent where the server knows no such thing.
    ThreadFollowed {
        conversation: ConversationId,
        root: String,
        followed: bool,
    },
    /// Every conversation the user shares their live location in now.
    LiveShares(Vec<crate::LiveShare>),
    /// Whether replies the user has not seen came to threads of a
    /// conversation that does not count them in `thread_unread`, as they
    /// show in the conversation too.
    UnreadThreads {
        conversation: ConversationId,
        any: bool,
    },
    /// The open thread's timeline holds all of it.
    ThreadExhausted {
        conversation: ConversationId,
        root: String,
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
    /// How a `SearchFurther` goes on, sent as it does.
    SearchedFurther {
        conversation: ConversationId,
        query: String,
        /// Matches found since the last time, in no order.
        messages: Vec<Message>,
        /// The time of the oldest message searched, where any was.
        back_to_ms: Option<i64>,
        /// The whole history has been searched.
        whole: bool,
        /// It has stopped: enough was found, nothing is left, or it failed.
        done: bool,
        error: Option<String>,
    },
}

/// The conversation list, and what is known about conversations.
#[derive(Debug, Clone)]
pub enum RoomEvent {
    /// Replace the whole conversation list.
    ConversationsReset(Vec<Conversation>),
    /// Insert or update one conversation.
    ConversationUpserted(Conversation),
    ConversationRemoved(ConversationId),
    /// A conversation the user asked for is ready: a contact added, a
    /// direct chat started, a room joined or an invitation accepted. The UI
    /// opens it once it is listed.
    ConversationReady(ConversationId),
    /// The open conversation's details: topic, and what the user may
    /// change.
    Details(ConversationDetails),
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
    /// The pinned messages of an open room, in the order pinned, as far as
    /// they loaded (Matrix).
    Pinned {
        conversation: ConversationId,
        messages: Vec<Message>,
    },
    /// The spaces the user joined, replacing the earlier list (Matrix).
    Spaces(Vec<Space>),
    /// The rooms of a space, as `ListSpaceRooms` asked: all pages loaded so
    /// far.
    SpaceRooms {
        space: ConversationId,
        rooms: Vec<SpaceChild>,
        /// More pages can be loaded.
        more: bool,
        error: Option<String>,
    },
    /// A room as `PreviewRoom` asked for it, by the same `target`.
    RoomPreview {
        target: String,
        result: Result<RoomPreview, String>,
    },
    /// A room's settings, as `FetchSettingsForm` asked, or why there are
    /// none.
    SettingsForm {
        conversation: ConversationId,
        result: Result<SettingsForm, String>,
    },
    /// Whether the settings `SaveSettingsForm` gave took.
    SettingsSaved {
        conversation: ConversationId,
        result: Result<(), String>,
    },
    /// Rooms in a server's public directory, as `ListPublicRooms` asked:
    /// all pages loaded so far.
    PublicRooms {
        /// The server whose directory it is; `None` for the account's own.
        server: Option<String>,
        query: String,
        rooms: Vec<SpaceChild>,
        more: bool,
        error: Option<String>,
    },
}

/// Attachments, pictures and what links point at.
#[derive(Debug, Clone)]
pub enum MediaEvent {
    /// The content of a message's attachment, as `FetchMedia` asked.
    Media {
        conversation: ConversationId,
        message_id: String,
        thumbnail: bool,
        /// The content is the whole file, not a smaller copy, even where a
        /// thumbnail was asked for. (Matrix animations come whole, and
        /// XMPP pictures do after the small copy their message holds.)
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
    /// The file `SaveMedia` asked for `early` at this path is on its way.
    /// Never sent for an encrypted one, which only shows once whole that
    /// nobody changed it.
    Arriving {
        path: std::path::PathBuf,
        file: std::sync::Arc<crate::Arriving>,
    },
    /// A file `SaveMedia` asked for is saved at this path.
    Saved(std::path::PathBuf),
    /// The file `SaveMedia` asked for at this path could not be saved.
    SaveFailed {
        path: std::path::PathBuf,
        error: String,
    },
    /// The content of a picture `FetchAvatar` or `FetchImage` asked for,
    /// by its key.
    Avatar {
        key: String,
        result: Result<std::sync::Arc<Vec<u8>>, String>,
    },
    /// What a link in a message points at, as `FetchLinkPreview` asked.
    LinkPreview {
        conversation: ConversationId,
        url: String,
        result: LinkPreviewResult,
    },
    /// The answer to `ListImagePacks`.
    ImagePacks {
        conversation: ConversationId,
        packs: Vec<ImagePack>,
        /// The user may make packs here.
        can_create: bool,
    },
    /// A change gave a pack another id (XMPP, where it comes from what the
    /// pack holds). Sent before the `ImagePacks` with it.
    PackReplaced { from: String, to: String },
    /// Changing or making a pack did not work.
    PackFailed(String),
}

/// End-to-end encryption, verification and recovery.
#[derive(Debug, Clone)]
pub enum EncryptionEvent {
    /// This device's encryption state changed (Matrix).
    Encryption(EncryptionStatus),
    /// A conversation's end-to-end encryption changed (XMPP OMEMO), or was
    /// asked for by opening it.
    Security(ConversationSecurity),
    /// People in an open conversation whose identity changed, replacing
    /// the earlier list for it (Matrix).
    IdentityChanges {
        conversation: ConversationId,
        changes: Vec<IdentityChange>,
    },
    /// Who the verification whose stages follow is with.
    VerificationWith(VerificationPeer),
    /// A device verification started, moved on, or ended (Matrix).
    Verification(VerificationStage),
    /// The existing device’s side of a Matrix QR sign-in.
    LoginGrant(LoginGrant),
    /// The session uses Matrix OAuth and can sign in another device in
    /// these ways.
    CanGrantLogin(GrantWays),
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
    /// The message keys are in the file at this path, or why they are not.
    KeysExported(Result<std::path::PathBuf, String>),
    /// How many message keys of a file were new, or why none were read.
    KeysImported(Result<usize, String>),
}

/// The user's account, its sessions and the people it knows.
#[derive(Debug, Clone)]
pub enum AccountEvent {
    /// The account's own picture, by its key, or none.
    OwnAvatar(Option<String>),
    /// The name the account shows to others, or none.
    OwnName(Option<String>),
    /// The availability the user set, once known.
    OwnPresence(OwnPresence),
    /// Whether read receipts are private (`m.read.private`): others do not
    /// see how far the user read.
    PrivateReceipts(bool),
    /// Whether the whole history of all rooms loads in the background.
    LoadsHistory(bool),
    /// What notifies the user where a conversation does not say. Never
    /// sent for accounts whose defaults cannot be changed.
    NotifyDefaults(NotifyDefaults),
    /// The addresses linked to the account, answering `ListAddresses`.
    Addresses(Result<Vec<LinkedAddress>, String>),
    /// Linking an address moved on, as `AddAddress` and `ConfirmAddress`
    /// asked.
    AddressStep(AddressStep),
    /// The public key the account's push app server signs pushes with
    /// (VAPID, base64url), for the platform to give its push distributor,
    /// or `None` if it signs none. Only XMPP accounts have one: Matrix push
    /// gateways do not sign.
    PushKey(Option<String>),
    /// People in the user directory matching `query`, as `SearchUsers`
    /// asked.
    UserMatches {
        query: String,
        users: Vec<Member>,
        error: Option<String>,
    },
    /// The answer to `ListMutualRooms`: the rooms the user shares with
    /// this person, or `None` where the server can't tell.
    MutualRooms {
        user: String,
        rooms: Option<Vec<ConversationId>>,
    },
    /// People whose messages and invitations the user does not see.
    IgnoredUsers(Vec<String>),
    /// The account's sessions, this device's first, answering
    /// `ListDevices`.
    Devices(Result<Vec<Device>, String>),
    /// Signing out other sessions needs this first; send
    /// `SignOutDevices` again with the password, or finish in the browser.
    SignOutNeeds(ResetAuth),
    /// How the account's password and the account itself are managed:
    /// `Some(url)` for an account managed on its server's web page (Matrix
    /// OAuth 2.0), where Caelum opens it; `None` when Caelum does it.
    AccountPage(Option<String>),
    /// Open this page of the account's server for the user, which finishes
    /// what they asked for there.
    OpenPage(String),
    /// The answer to `ChangePassword`.
    PasswordChanged(Result<(), String>),
    /// `DeleteAccount` failed; on success the account logs out instead.
    DeleteFailed(String),
}
