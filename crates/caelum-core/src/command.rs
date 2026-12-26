// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What the UI asks backends to do.

use crate::call::{CallDescription, CallId, IceCandidate};
use crate::model::*;

/// Something the UI asks a backend to do.
#[derive(Debug, Clone)]
pub enum BackendCommand {
    /// Opening, reading and filing conversations.
    Conversation(ConversationCommand),
    /// Sending messages, and acting on ones there are.
    Message(MessageCommand),
    /// Threads of replies to a message.
    Thread(ThreadCommand),
    /// Loading attachments, pictures and what links point at.
    Media(MediaCommand),
    /// Finding, making and managing group conversations.
    Room(RoomCommand),
    /// End-to-end encryption: turning it on, trust, verification and recovery.
    Encryption(EncryptionCommand),
    /// The user's account, its sessions and the people it knows.
    Account(AccountCommand),
    /// Voice and video calls.
    Call(CallCommand),
    /// Log out on the server and delete local data and secrets.
    Logout,
    /// Stop the task but keep the session for the next start.
    Shutdown,
    /// The app came to the front, or went to the background (on desktop,
    /// its window lost focus). Meanwhile the server may hold back what is
    /// not urgent, such as presence and typing (XMPP Client State
    /// Indication); messages still come at once.
    SetInForeground(bool),
    /// Have the server wake this device through this push endpoint when something notifies, or stop with `None`.
    SetPush(Option<PushEndpoint>),
    /// A push for this account arrived with this content while the app ran
    /// in the background: notify what it is about.
    Pushed(Vec<u8>),
    /// The digits the device that scanned this one's sign-in code shows,
    /// answering `SignInQr::EnterDigits`. Means nothing once signed in.
    SignInDigits(u8),
}

crate::backend::groups!(BackendCommand {
    Conversation(ConversationCommand),
    Message(MessageCommand),
    Thread(ThreadCommand),
    Media(MediaCommand),
    Room(RoomCommand),
    Encryption(EncryptionCommand),
    Account(AccountCommand),
    Call(CallCommand),
});

/// Voice and video calls. The backend answers what it can with
/// [`crate::CallEvent`]s, and says with `Ended` that a call is over, unless
/// the UI ended it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallCommand {
    /// Call the people of a conversation, or join the call that goes on
    /// there.
    Start {
        call: CallId,
        conversation: ConversationId,
        video: bool,
        /// Call by the older calls between two (see
        /// [`crate::Capabilities::legacy_calls`]).
        legacy: bool,
    },
    /// Take an incoming call.
    Accept(CallId),
    Decline(CallId),
    /// What this side offers, or answers to the other's offer.
    Describe {
        call: CallId,
        description: CallDescription,
    },
    /// More addresses of this device.
    Candidates {
        call: CallId,
        candidates: Vec<IceCandidate>,
        /// There are no more.
        last: bool,
    },
    /// Whether there is sound to hear and the camera is on now, and whether
    /// the user shares a screen.
    SetSending {
        call: CallId,
        sound: bool,
        pictures: bool,
        screen: bool,
    },
    /// Leave a call, or stop calling. `failed` says that no connection came
    /// about, or that it broke.
    HangUp {
        call: CallId,
        failed: bool,
    },
}

/// Opening, reading and filing conversations.
#[derive(Debug, Clone)]
pub enum ConversationCommand {
    /// Start live updates of a conversation's timeline.
    OpenConversation(ConversationId),
    /// Stop live updates; the backend may free resources.
    CloseConversation(ConversationId),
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
    /// Tell the conversation the user started or stopped typing.
    SetTyping {
        conversation: ConversationId,
        typing: bool,
    },
    /// Messages in a conversation that contain `query`, ignoring case;
    /// answered by `SearchResults`.
    Search {
        conversation: ConversationId,
        query: String,
    },
    /// Go on with a search through older history than the device holds, back
    /// to the start, until enough is found; answered by `SearchedFurther`s.
    /// Another search ends it.
    SearchFurther {
        conversation: ConversationId,
        query: String,
        /// The ids of the messages already found.
        known: Vec<String>,
    },
    /// Stop a `SearchFurther`.
    StopSearch(ConversationId),
    /// Choose what in a conversation notifies the user.
    SetNotify {
        conversation: ConversationId,
        level: NotifyLevel,
    },
    /// Mark a conversation unread to come back to it, or clear the mark.
    SetMarkedUnread {
        conversation: ConversationId,
        unread: bool,
    },
    /// Put a conversation in a group, or take it out.
    SetTag {
        conversation: ConversationId,
        tag: ConversationTag,
        on: bool,
    },
    /// Leave a group conversation, and stop joining it on other devices
    /// (XMPP bookmarks).
    LeaveConversation(ConversationId),
    /// Join a conversation the user was invited to, or decline.
    AnswerInvite {
        conversation: ConversationId,
        accept: bool,
    },
}

/// Sending messages, and acting on ones there are.
#[derive(Debug, Clone)]
pub enum MessageCommand {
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
    /// Upload a file and send it as a message.
    SendFile {
        conversation: ConversationId,
        path: std::path::PathBuf,
        /// Text that belongs to the file, or nothing.
        caption: String,
        /// As for `SendText`: about the caption.
        reply_to: Option<String>,
        mentions: Vec<Member>,
        /// As for `SendText`.
        thread: Option<String>,
    },
    /// Upload a recorded voice message and send it, with how long it lasts
    /// and its waveform (values up to [`WAVEFORM_MAX`]).
    SendVoice {
        conversation: ConversationId,
        path: std::path::PathBuf,
        duration_ms: u64,
        waveform: Vec<u16>,
        /// As for `SendText`.
        thread: Option<String>,
    },
    /// Send a sticker from one of the conversation's image packs.
    SendSticker {
        conversation: ConversationId,
        /// The pack's id and the sticker's shortcode in it.
        pack: String,
        shortcode: String,
        /// As for `SendText`.
        thread: Option<String>,
    },
    /// Add the user's reaction `key` to a message, or remove it if present.
    ToggleReaction {
        conversation: ConversationId,
        message_id: String,
        key: String,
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
    /// Start a poll (Matrix, MSC3381).
    CreatePoll {
        conversation: ConversationId,
        poll: NewPoll,
        /// As for `SendText`.
        thread: Option<String>,
    },
    /// Change a poll the user started, which nobody voted in yet (Matrix).
    EditPoll {
        conversation: ConversationId,
        message_id: String,
        poll: NewPoll,
    },
    /// Share a place.
    SendLocation {
        conversation: ConversationId,
        location: crate::Location,
        /// It is where the user is now, not some other place.
        own: bool,
        /// As for `SendText`.
        thread: Option<String>,
    },
    /// Share where the user is, as they move, for so long (Matrix). It goes
    /// on over a restart of the app.
    StartLiveLocation {
        conversation: ConversationId,
        duration_ms: u64,
    },
    /// Stop that early.
    StopLiveLocation(ConversationId),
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
}

/// Threads of replies to a message.
#[derive(Debug, Clone)]
pub enum ThreadCommand {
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
        /// The Matrix event ID of the thread root, even outside the loaded
        /// timeline; the message id of an XMPP message in the thread, or of
        /// the one it answers.
        root: String,
    },
    CloseThread(ConversationId),
    /// Get notified of replies in the open thread, or no longer; answered
    /// by `ThreadFollowed`.
    FollowThread {
        conversation: ConversationId,
        root: String,
        follow: bool,
    },
    /// Load earlier replies of the open thread, answered by
    /// `ThreadExhausted` once its first message is there.
    LoadOlderInThread(ConversationId),
}

/// Loading attachments, pictures and what links point at.
#[derive(Debug, Clone)]
pub enum MediaCommand {
    /// Load a message's attachment, answered by `Media`. With `thumbnail`,
    /// a smaller version will do if the protocol offers one.
    FetchMedia {
        conversation: ConversationId,
        message_id: String,
        thumbnail: bool,
    },
    /// Download a message's attachment to a file. With `early`, its start
    /// is wanted before the rest is here, and `Arriving` hands it over if
    /// it can be used unchecked.
    SaveMedia {
        conversation: ConversationId,
        message_id: String,
        path: std::path::PathBuf,
        early: bool,
    },
    /// Load a picture: a conversation's, a sender's or the account's own,
    /// by its key; answered by `Avatar`.
    FetchAvatar(String),
    /// Load a custom emoji or sticker by its key, whole rather than cropped
    /// to a square; answered by `Avatar`.
    FetchImage(String),
    /// What a link in a message of the conversation points at, answered
    /// by `LinkPreview`. Without `asked`, the backend answers `AskFirst`
    /// where fetching it would tell someone not trusted about the user.
    FetchLinkPreview {
        conversation: ConversationId,
        url: String,
        asked: bool,
    },
    /// The custom emoji and stickers that can be used in a conversation;
    /// answered by `ImagePacks`.
    ListImagePacks(ConversationId),
    /// Make a pack of these pictures; answered by `ImagePacks`, as are the
    /// next two. On Matrix the pack belongs to the conversation, on XMPP to
    /// the account.
    CreatePack {
        conversation: ConversationId,
        name: String,
        pictures: Vec<std::path::PathBuf>,
    },
    /// Change a pack of the conversation, by its id.
    ChangePack {
        conversation: ConversationId,
        pack: String,
        change: PackChange,
    },
    /// Add the pack that a sticker is from to the account's. Only where
    /// [`Capabilities::own_stickers`](crate::Capabilities::own_stickers).
    AddStickerPack {
        conversation: ConversationId,
        message_id: String,
    },
}

/// Finding, making and managing group conversations.
#[derive(Debug, Clone)]
pub enum RoomCommand {
    /// Join a Matrix room (id or alias) or an XMPP MUC (bare JID).
    Join(String),
    /// What there is to know about a room before joining it, by its id or
    /// alias; answered by `RoomPreview`. Only where
    /// [`Capabilities::room_previews`](crate::Capabilities::room_previews).
    PreviewRoom(String),
    /// Create a group chat and invite people to it; answered by
    /// `ConversationReady` once it is set up. A `private` one is for its
    /// members only, and encrypted.
    CreateRoom {
        name: String,
        private: bool,
        invite: Vec<String>,
        /// The space to list it in, whose members may join a private one
        /// without an invitation (Matrix).
        space: Option<ConversationId>,
    },
    /// Create a space, a group of rooms, and invite people to it; answered
    /// by `ConversationReady` (Matrix). Anyone who knows its address may
    /// join one that is not `private`.
    CreateSpace {
        name: String,
        private: bool,
        invite: Vec<String>,
        /// The space to list it in, whose members may join a private one
        /// without an invitation.
        space: Option<ConversationId>,
    },
    /// List a room the user joined in a space, or take a room out of it
    /// (Matrix).
    SetInSpace {
        space: ConversationId,
        room: ConversationId,
        listed: bool,
    },
    /// Move a room in a space's list to right after another, or to its
    /// start, for all who see the space (Matrix).
    MoveInSpace {
        space: ConversationId,
        room: ConversationId,
        after: Option<ConversationId>,
    },
    /// Suggest one of a space's rooms to its members, or no longer
    /// (Matrix).
    SetSuggested {
        space: ConversationId,
        room: ConversationId,
        suggested: bool,
    },
    /// List the rooms of a space the user joined, or load more of them;
    /// answered by `SpaceRooms`. `Join` joins one (Matrix).
    ListSpaceRooms { space: ConversationId, more: bool },
    /// List the rooms in a server's public directory, or load more of
    /// them; answered by `PublicRooms`. `Join` joins one.
    ListPublicRooms {
        server: Option<String>,
        query: String,
        more: bool,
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
    /// Set a room's picture from an image file, or remove it with `None`.
    SetRoomAvatar {
        conversation: ConversationId,
        path: Option<std::path::PathBuf>,
    },
    /// A room's settings that come as a form; answered by
    /// `SettingsForm`. Only where the room's details say `can_configure`.
    FetchSettingsForm(ConversationId),
    /// Change some of those settings, given by name with their values: a
    /// switch takes `1` or `0`. Answered by `SettingsSaved`.
    SaveSettingsForm {
        conversation: ConversationId,
        changes: Vec<(String, Vec<String>)>,
    },
    /// Pin a message in its room, or unpin it (Matrix event ID).
    SetPinned {
        conversation: ConversationId,
        event_id: String,
        pinned: bool,
    },
    /// Remove someone from a room. They may join again.
    Kick {
        conversation: ConversationId,
        user: String,
        reason: Option<String>,
    },
    /// Close a room for everyone, for good, as its owner (XMPP).
    DestroyRoom(ConversationId),
    /// Ask a room's moderators to let the user write there (XMPP voice
    /// requests).
    AskToWrite(ConversationId),
    /// Answer a member who asked that, as a moderator.
    AnswerAskToWrite {
        conversation: ConversationId,
        user: String,
        allow: bool,
    },
    /// Let someone write in a moderated room, or only read, without their
    /// asking (XMPP). Only where `RoomSettings::can_give_voice`.
    SetVoice {
        conversation: ConversationId,
        user: String,
        voice: bool,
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
        rule: JoinRule,
        /// The spaces whose members may join, for the rules that go by
        /// them.
        spaces: Vec<ConversationId>,
    },
    SetHistoryVisibility {
        conversation: ConversationId,
        visibility: HistoryVisibility,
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

/// End-to-end encryption: turning it on, trust, verification and recovery.
#[derive(Debug, Clone)]
pub enum EncryptionCommand {
    /// Turn end-to-end encryption of a conversation on or off (XMPP OMEMO).
    /// A Matrix room can only have it turned on, for good.
    SetEncryption {
        conversation: ConversationId,
        enabled: bool,
    },
    /// Trust or distrust one device's key (XMPP OMEMO).
    SetKeyTrust {
        conversation: ConversationId,
        owner: String,
        device: String,
        trust: KeyTrust,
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
    /// Unlock secret storage with a recovery key or passphrase, which also
    /// verifies this device (Matrix).
    Recover(String),
    /// Set up recovery; answered by `RecoveryKey` or `RecoveryFailed`. The
    /// passphrase, if any, unlocks what the key does (Matrix).
    EnableRecovery { passphrase: Option<String> },
    /// Make a new recovery key for a lost one; answered by `RecoveryKey`,
    /// `ResetNeeds` (then send this again, with the password if asked) or
    /// `RecoveryFailed`. On a verified device only the key changes; on an
    /// unverified one the user's whole encryption identity is reset, and
    /// messages only the old one could read are lost. The passphrase is as
    /// for `EnableRecovery`, and counts when the reset starts (Matrix).
    ResetRecovery {
        password: Option<String>,
        passphrase: Option<String>,
    },
    /// Save the keys of every encrypted message this device can read to a
    /// file that a passphrase protects; answered by `KeysExported` (where
    /// [`Capabilities::key_files`](crate::Capabilities::key_files)).
    ExportKeys {
        path: std::path::PathBuf,
        passphrase: String,
    },
    /// Read such a file; answered by `KeysImported`.
    ImportKeys {
        path: std::path::PathBuf,
        passphrase: String,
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
    /// Show or go by a sign-in code, check the digits, or continue after
    /// browser consent.
    GrantLogin(GrantAction),
    /// Decline or abandon the current verification (Matrix).
    CancelVerification,
}

/// The user's account, its sessions and the people it knows.
#[derive(Debug, Clone)]
pub enum AccountCommand {
    /// Add a contact by address, asking to see their presence (XMPP), or
    /// start a direct chat with a user, reusing one there is (Matrix).
    AddContact(String),
    /// Accept or decline a contact's request to add the user (XMPP).
    /// Accepting also asks to add them back.
    AnswerContactRequest {
        conversation: ConversationId,
        accept: bool,
    },
    /// Remove a contact from the roster, which ends presence subscriptions
    /// both ways (XMPP).
    RemoveContact(ConversationId),
    /// Look people up in the user directory; answered by `UserMatches`.
    SearchUsers(String),
    /// The rooms the user shares with a person (Matrix user ID); answered
    /// by `MutualRooms`.
    ListMutualRooms(String),
    /// Stop or start seeing someone's messages and invitations.
    SetIgnored {
        user: String,
        ignored: bool,
    },
    /// Tell the server's administrators about a message, room or user.
    Report {
        target: ReportTarget,
        reason: String,
    },
    /// Change the name the account shows to others; answered by `OwnName`.
    SetDisplayName(String),
    /// Set the account's picture from an image file, or remove it with
    /// `None`; answered by `OwnAvatar`.
    SetOwnAvatar(Option<std::path::PathBuf>),
    /// Set the user's availability and status message.
    SetPresence(OwnPresence),
    /// Keep read receipts to the user's own devices, or show them to all.
    SetPrivateReceipts(bool),
    /// Load the whole history of all rooms in the background to search it,
    /// or only the last months (where [`Capabilities::loads_history`](crate::Capabilities::loads_history));
    /// answered by `LoadsHistory`.
    SetLoadsHistory(bool),
    /// Set what notifies the user in conversations without a level of
    /// their own: those of two people if `direct`, else larger rooms. The
    /// level is every message or mentions only; answered by
    /// `NotifyDefaults`.
    SetNotifyDefault {
        direct: bool,
        level: NotifyLevel,
    },
    /// Have a word notify the user, or no longer; answered by
    /// `NotifyDefaults`.
    SetKeyword {
        keyword: String,
        on: bool,
    },
    /// Set how something notifies the user; answered by `NotifyDefaults`.
    SetAlert {
        about: crate::NotifyAbout,
        alert: crate::Alert,
    },
    /// Have nothing notify the user, or what the settings say again;
    /// answered by `NotifyDefaults`.
    SetAllNotificationsOff(bool),
    /// List the addresses linked to the account; answered by `Addresses`
    /// (where [`Capabilities::linked_addresses`](crate::Capabilities::linked_addresses),
    /// as are the next four).
    ListAddresses,
    /// Link an address to the account; answered by `AddressStep`.
    AddAddress(LinkedAddress),
    /// The user confirmed the message sent to the address, with the code in
    /// it if it asks for one.
    ConfirmAddress {
        code: Option<String>,
        password: String,
    },
    /// Give up linking an address.
    CancelAddress,
    RemoveAddress(LinkedAddress),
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
}
