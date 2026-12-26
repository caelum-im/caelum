// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Application state: accounts, their conversations and timelines, fed by
//! backend events.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_channel::Sender;
use caelum_core::{
    AccountCommand, AccountHandle, AccountId, AttachmentKind, BackendCommand, BackendEvent,
    BackendTask, Capabilities, Conversation, ConversationCommand, ConversationDetails,
    ConversationId, ConversationList, ConversationSecurity, Device, EncryptionCommand,
    EncryptionStatus, IdentityChange, ImagePack, KeyTrust, LinkedAddress, LoginRequest,
    MediaCommand, Member, Message, MessageCommand, MessageKind, MessageState, Notification,
    NotifyLevel, OwnPresence, PackChange, Protocol, PushEndpoint, ResetAuth, RoomCommand, Runtime,
    SignInCode, SignInQr, Space, SpaceChild, StartMode, Storage, ThreadCommand, Timeline,
    Timelines, VerificationPeer, VerificationStage, account_channels,
};
use gpui::{Context, EventEmitter, Task};

use crate::images::Picture;

pub mod calls;
mod events;
#[cfg(test)]
mod tests;

#[derive(Clone, Debug, PartialEq)]
pub enum Connection {
    Connecting,
    Online,
    Offline(String),
}

/// Progress of a recovery step started from the UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RecoveryTask {
    Grant(caelum_core::LoginGrant),
    #[default]
    Idle,
    Unlocking,
    Enabling,
    Unlocked,
    /// Recovery was set up; the key is shown once.
    NewKey(String),
    Failed(String),
    /// Resetting a lost recovery key.
    Resetting,
    /// The reset needs the account password; `retry` after a wrong one.
    ResetPassword {
        retry: bool,
    },
    /// The reset waits for approval in the browser, at this URL.
    ResetApproval(String),
}

/// What becomes of the file with message keys being written or read
/// (Matrix).
#[derive(Clone, Debug, PartialEq)]
pub enum KeyFile {
    Working,
    Exported(Result<PathBuf, String>),
    Imported(Result<usize, String>),
}

/// An address being linked to the account (Matrix).
#[derive(Clone, Debug, PartialEq)]
pub enum Linking {
    /// The user may enter one. `working` while the server is asked to send
    /// it a message.
    Enter {
        working: bool,
        error: Option<String>,
    },
    /// The user has to confirm the message sent to it, with the code in it
    /// if `code`.
    Confirm {
        address: LinkedAddress,
        code: bool,
        working: bool,
        error: Option<String>,
    },
}

impl Default for Linking {
    fn default() -> Self {
        Self::Enter {
            working: false,
            error: None,
        }
    }
}

impl Linking {
    pub fn is_working(&self) -> bool {
        let (Self::Enter { working, .. } | Self::Confirm { working, .. }) = self;
        *working
    }

    pub fn error(&self) -> Option<&str> {
        let (Self::Enter { error, .. } | Self::Confirm { error, .. }) = self;
        error.as_deref()
    }

    /// The server was asked, and has yet to answer.
    pub fn asked(&mut self) {
        let (Self::Enter { working, error } | Self::Confirm { working, error, .. }) = self;
        *working = true;
        *error = None;
    }

    pub fn failed(&mut self, reason: String) {
        let (Self::Enter { working, error } | Self::Confirm { working, error, .. }) = self;
        *working = false;
        *error = Some(reason);
    }
}

pub struct Account {
    pub id: AccountId,
    pub protocol: Protocol,
    /// MXID or JID; what the user typed until the server confirms it.
    pub user_id: String,
    pub connection: Connection,
    /// Short sync status line, empty when idle.
    pub status: String,
    /// `true` from login start until the first `LoggedIn`.
    pub signing_in: bool,
    /// How this device can sign in another one with a QR code (Matrix).
    pub grant_ways: caelum_core::GrantWays,
    pub conversations: ConversationList,
    pub timelines: Timelines,
    /// `None` until the backend reports it, which only Matrix does: OMEMO's
    /// is per conversation, in `security`.
    pub encryption: Option<EncryptionStatus>,
    /// The device verification being shown, if any.
    pub verification: Option<VerificationStage>,
    /// Who the verification is with.
    pub verification_with: VerificationPeer,
    pub recovery: RecoveryTask,
    /// End-to-end encryption of open conversations, where the protocol
    /// reports it per conversation (XMPP OMEMO).
    pub security: HashMap<ConversationId, ConversationSecurity>,
    /// Topic and rights of open conversations.
    pub details: HashMap<ConversationId, ConversationDetails>,
    /// People in open conversations whose identity changed (Matrix).
    pub identity_changes: HashMap<ConversationId, Vec<IdentityChange>>,
    /// The last members found to mention: in which conversation, for what
    /// the user typed, and who.
    pub member_matches: Option<(ConversationId, String, Vec<Member>)>,
    /// Everyone in open group conversations, once listed for their
    /// details.
    pub members: HashMap<ConversationId, Vec<Member>>,
    /// The account's own picture, by its key.
    pub avatar: Option<String>,
    /// The name the account shows to others, when it has one.
    pub display_name: Option<String>,
    /// Pictures of conversations and people, by key.
    pub avatars: HashMap<String, Avatar>,
    /// Pictures asked for by [`Self::shown_avatar`], still on their way.
    asked_avatars: RefCell<HashSet<String>>,
    /// The spaces the user joined (Matrix).
    pub spaces: Vec<Space>,
    /// The account's sessions, once listed, or why they could not be.
    pub devices: Option<Result<Vec<Device>, String>>,
    /// Signing other sessions out waits for this.
    pub sign_out_needs: Option<ResetAuth>,
    /// The email addresses and phone numbers linked to the account, once
    /// listed (Matrix).
    pub addresses: Option<Result<Vec<LinkedAddress>, String>>,
    /// The address being linked.
    pub linking: Linking,
    /// The people whose messages the user does not see (Matrix).
    pub ignored: Vec<String>,
    /// The rooms the user shares with people, by their user ID, once
    /// listed; `None` where the server can't tell (Matrix).
    pub mutual_rooms: HashMap<String, Option<Vec<ConversationId>>>,
    /// The custom emoji and stickers each conversation can use, once
    /// listed.
    pub image_packs: HashMap<ConversationId, Vec<ImagePack>>,
    /// The conversations in which the user can make packs.
    pub makes_packs: HashSet<ConversationId>,
    /// The ids that packs changed since had before, and what they are now.
    pub replaced_packs: HashMap<String, String>,
    /// The id of the sticker pack being added (XMPP).
    pub adding_pack: Option<String>,
    /// The availability the user set, once known (Matrix).
    pub presence: Option<OwnPresence>,
    /// Read receipts go only to the user's own devices (Matrix).
    pub private_receipts: bool,
    /// The whole history of its rooms loads in the background to be
    /// searched (Matrix).
    pub loads_history: bool,
    /// What notifies where a conversation does not say, once known, for
    /// accounts that can change it (Matrix).
    pub notify_defaults: Option<caelum_core::NotifyDefaults>,
    /// Conversations with unseen replies in threads that their unread count
    /// leaves out (XMPP).
    pub unread_threads: HashSet<ConversationId>,
    /// Where the user shares their live location (Matrix).
    pub live_shares: Vec<caelum_core::LiveShare>,
    /// The pinned messages of open rooms (Matrix).
    pub pinned: HashMap<ConversationId, Vec<Message>>,
    /// The last people found in the user directory: for what, who, and any
    /// error.
    pub user_matches: Option<(String, Vec<Member>, Option<String>)>,
    /// How the password and the account are managed, once known:
    /// `Some(url)` on the server's page, `None` in Caelum.
    pub account_page: Option<Option<String>>,
    /// A page of the server to open for the user, once.
    pub open_page: Option<String>,
    /// How the last password change went.
    pub password_changed: Option<Result<(), String>>,
    /// Why the account could not be closed.
    pub delete_failed: Option<String>,
    pub key_file: Option<KeyFile>,
    handle: AccountHandle,
    /// The backend task; `None` for demo accounts, or once shutdown took it.
    task: Option<BackendTask>,
}

impl Account {
    /// The server the account is on: what follows the `:` of an MXID or
    /// the `@` of a JID.
    pub fn server(&self) -> &str {
        match self.protocol {
            Protocol::Matrix => self.user_id.split_once(':').map_or("", |(_, s)| s),
            Protocol::Xmpp => {
                let bare = self.user_id.split('/').next().unwrap_or_default();
                bare.split_once('@').map_or(bare, |(_, s)| s)
            }
        }
    }

    pub fn send(&self, command: impl Into<BackendCommand>) {
        self.handle.send(command);
    }

    /// The picture known by `key`, once loaded.
    pub fn avatar_image(&self, key: Option<&str>) -> Option<Picture> {
        match self.avatars.get(key?)? {
            Avatar::Ready(image) => Some(image.clone()),
            Avatar::Loading | Avatar::Failed => None,
        }
    }

    /// The picture known by `key`, as [`Self::avatar_image`], asked for the
    /// first time it is to show: for long lists of people, of whom few are
    /// ever in sight.
    pub fn shown_avatar(&self, key: Option<&str>) -> Option<Picture> {
        let key = key?;
        if !self.avatars.contains_key(key) && !self.asked_avatars.borrow().contains(key) {
            self.asked_avatars.borrow_mut().insert(key.to_owned());
            self.handle.send(MediaCommand::FetchAvatar(key.to_owned()));
        }
        self.avatar_image(Some(key))
    }

    /// Asks for the pictures not asked for yet.
    fn request_avatars<'a>(&mut self, keys: impl IntoIterator<Item = &'a String>) {
        for key in keys {
            if !self.avatars.contains_key(key) && !self.asked_avatars.borrow().contains(key) {
                self.avatars.insert(key.clone(), Avatar::Loading);
                self.handle.send(MediaCommand::FetchAvatar(key.clone()));
            }
        }
    }

    /// Asks for the custom emoji and stickers not asked for yet, whole
    /// rather than cropped.
    fn request_images<'a>(&mut self, keys: impl IntoIterator<Item = &'a String>) {
        for key in keys {
            if !self.avatars.contains_key(key) {
                self.avatars.insert(key.clone(), Avatar::Loading);
                self.handle.send(MediaCommand::FetchImage(key.clone()));
            }
        }
    }

    /// Asks for the pictures `messages` show: their senders' and readers',
    /// and the custom emoji in their text and reactions.
    fn request_pictures(&mut self, messages: &[Message]) {
        self.request_avatars(messages.iter().flat_map(|m| {
            let readers = m.read_by.iter().filter_map(|r| r.avatar.as_ref());
            m.sender_avatar.iter().chain(readers)
        }));
        self.request_images(messages.iter().flat_map(|m| {
            let text = m.formatted.iter().flat_map(|rich| rich.emoticon_keys());
            let reactions = m
                .reactions
                .iter()
                .map(|r| &r.key)
                .filter(|key| key.starts_with("mxc://"));
            text.chain(reactions)
        }));
    }
}

/// A picture of a conversation or a person.
#[derive(Clone)]
pub enum Avatar {
    Loading,
    Ready(Picture),
    /// Initials show instead.
    Failed,
}

/// The rooms of a space, as the user browses them.
pub struct SpaceRooms {
    pub space: ConversationId,
    pub rooms: Vec<SpaceChild>,
    pub loading: bool,
    pub more: bool,
    pub error: Option<String>,
    /// What about the space the user is changing.
    pub edit: Option<SpaceEdit>,
}

/// A change to a space the user is making.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceEdit {
    /// Listing more of the user's rooms in it.
    Rooms,
    /// The order of its rooms, and which it suggests.
    Order,
    Invite,
    /// Its name, topic and picture.
    Settings,
    /// Leaving it, once confirmed.
    Leave,
}

/// The settings a room's server offers, while the user changes them.
pub struct RoomForm {
    pub conversation: ConversationId,
    /// `None` until the server answered.
    pub form: Option<Result<caelum_core::SettingsForm, String>>,
    /// The changes are on their way.
    pub saving: bool,
    /// Why the last changes did not take.
    pub error: Option<String>,
}

/// A room the user looks at before joining it.
pub struct PreviewedRoom {
    /// The address it was asked for by, which joining goes by too.
    pub target: String,
    /// `None` until the server answered.
    pub result: Option<Result<caelum_core::RoomPreview, String>>,
}

/// A server's public room directory, as the user browses it.
pub struct Directory {
    /// Whose directory: `None` for the account's own server.
    pub server: Option<String>,
    pub query: String,
    pub rooms: Vec<SpaceChild>,
    pub loading: bool,
    pub more: bool,
    pub error: Option<String>,
}

/// Which conversations the list shows, beyond a space.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ListFilter {
    #[default]
    All,
    /// Those with unread messages, or marked unread.
    Unread,
    /// One of the user's own groups.
    Tag(String),
    LowPriority,
}

/// A search of the open conversation.
#[derive(Default)]
pub struct Search {
    /// What was searched for; empty before the first search.
    pub query: String,
    pub loading: bool,
    pub messages: Vec<Message>,
    pub note: Option<String>,
    pub error: Option<String>,
    /// It is going on through older history than the device holds.
    pub further: bool,
    /// How far back it went on.
    pub back_to_ms: Option<i64>,
    /// It went through the whole history.
    pub whole: bool,
}

/// What a link in a message shows under it.
#[derive(Clone)]
pub enum LinkPreview {
    Loading,
    Ready {
        url: String,
        title: Option<String>,
        description: Option<String>,
        site: Option<String>,
        image: Option<Picture>,
    },
    /// Loading it would tell someone about the user; the user may ask.
    AskFirst,
    /// Nothing to show.
    None,
}

/// How long a notice shows.
const NOTICE_SHOWN: std::time::Duration = std::time::Duration::from_secs(5);

/// Changes views react to beyond a plain re-render.
pub enum ChatEvent {
    /// The timeline of this conversation changed.
    TimelineChanged(AccountId, ConversationId),
    /// The preview of a message's image loaded or failed.
    PreviewChanged(AccountId, ConversationId, String),
    /// What a link in the conversation shows changed.
    LinkPreviewChanged(AccountId, ConversationId, String),
    LoginSucceeded(AccountId),
    LoginFailed(String),
    /// Sign-in continues on this web page.
    ContinueInBrowser(String),
    /// Sign-in continues on another device, with this code.
    SignInCode(SignInCode),
    /// Signing in with a QR code shown here moved on.
    SignInQr(SignInQr),
    /// Show a system notification for this conversation, replacing the one
    /// it has.
    Notify(AccountId, Notification),
    /// Remove the conversation's system notification: it was read.
    DismissNotification(AccountId, ConversationId, Option<String>),
    /// The account's pushes are signed with this key (VAPID), or none.
    PushKey(AccountId, Option<String>),
    /// The file asked for early at this path is on its way.
    Arriving(PathBuf, Arc<caelum_core::Arriving>),
    /// A file the user asked to save is at this path.
    Saved(PathBuf),
    /// The file the user asked to save at this path could not be saved.
    SaveFailed(PathBuf),
}

/// The image of a message, as shown in its bubble.
#[derive(Clone)]
pub enum Preview {
    Loading,
    Ready {
        image: Picture,
        /// Width and height in pixels.
        size: (u32, u32),
        /// The picture is the attachment's whole file, not a thumbnail.
        whole: bool,
    },
    Failed(String),
}

impl Preview {
    /// Read just the header here. Pixels are decoded when the picture is visible.
    pub fn decode(bytes: Arc<Vec<u8>>) -> Preview {
        use imagesize::ImageType;
        let Ok(kind) = imagesize::image_type(&bytes) else {
            return Preview::Failed("This image format cannot be shown".into());
        };
        let Some(size) = imagesize::blob_size(&bytes)
            .ok()
            .and_then(|s| Some((u32::try_from(s.width).ok()?, u32::try_from(s.height).ok()?)))
            .filter(|&(w, h)| w > 0 && h > 0)
        else {
            return Preview::Failed("The image is damaged".to_owned());
        };
        let image = match kind {
            ImageType::Jpeg
            | ImageType::Bmp
            | ImageType::Tiff
            | ImageType::Gif
            | ImageType::Webp
            | ImageType::Png
            | ImageType::Heif(imagesize::Compression::Av1) => Picture::new(kind, bytes),
            _ => return Preview::Failed("This image format cannot be shown".into()),
        };
        Preview::Ready {
            image,
            size,
            whole: false,
        }
    }
}

/// A thread shown in place of the open conversation's timeline.
pub struct OpenThread {
    /// The Matrix event ID of the thread root.
    pub root: String,
    pub timeline: Timeline,
    /// Whether its replies notify the user, where the server keeps that.
    pub followed: Option<bool>,
}

#[derive(Default)]
pub struct ThreadList {
    pub entries: Vec<caelum_core::ThreadEntry>,
    pub loading: bool,
    pub more: bool,
    pub error: Option<String>,
}

pub struct ChatState {
    runtime: Runtime,
    storage: Storage,
    events: Sender<(AccountId, BackendEvent)>,
    pub accounts: Vec<Account>,
    pub active_account: Option<AccountId>,
    pub active_conversation: Option<ConversationId>,
    /// The thread of the open conversation being read, if any.
    pub thread: Option<OpenThread>,
    pub thread_list: Option<ThreadList>,
    pub error: Option<String>,
    /// Something done that the user may want to know, such as a saved file.
    pub notice: Option<String>,
    /// The newest message the open conversation was marked read up to.
    marked_read: Option<String>,
    /// Whether the window has focus (on Android: the app is in front).
    /// Messages count as read only while it does.
    window_active: bool,
    /// A conversation the backend reported ready, which opens once it is
    /// listed.
    open_when_listed: Option<(AccountId, ConversationId, Option<String>)>,
    /// Image previews of the open conversation's messages, by message id.
    previews: HashMap<String, Preview>,
    /// How far attachments of the open conversation have downloaded, by
    /// message id: bytes received, and the size where known.
    downloads: HashMap<String, (u64, Option<u64>)>,
    /// Attachments being saved, by the path they go to: their message ids.
    saving: HashMap<PathBuf, String>,
    /// Conversations with a system notification showing.
    notified: HashSet<(AccountId, ConversationId, Option<String>)>,
    /// The platform scans QR codes (see [`ChatState::on_device`]).
    can_scan_qr: Arc<AtomicBool>,
    /// Follows where the device goes, if the platform can.
    follow_location: Option<caelum_core::LocationFollower>,
    /// Finds out whether there is a camera now, where that may change.
    camera_check: Option<crate::CameraCheck>,
    /// It is finding out.
    camera_asked: bool,
    /// Text written and not sent, by conversation and thread.
    drafts: crate::drafts::Drafts,
    /// The space whose rooms the conversation list shows, if one.
    pub space: Option<ConversationId>,
    /// The rooms of a space the user browses, to join them.
    pub space_rooms: Option<SpaceRooms>,
    /// The conversation such a page took the place of.
    before_page: Option<ConversationId>,
    /// The room the user looks at before joining it.
    pub previewed: Option<PreviewedRoom>,
    /// The settings of a room the user changes (XMPP).
    pub room_form: Option<RoomForm>,
    /// The search of the open conversation, while it shows.
    pub search: Option<Search>,
    /// The public room directory, while the user browses it.
    pub directory: Option<Directory>,
    /// Which conversations the list shows.
    pub list_filter: ListFilter,
    /// How messages arrive while the app is closed, where the platform
    /// gives a choice (see [`crate::PlatformHooks::background`]).
    pub background: Option<crate::BackgroundState>,
    /// What links show, by account, conversation and link.
    link_previews: HashMap<(AccountId, ConversationId, String), LinkPreview>,
    /// Recent emojis and the skin tone, kept on this device.
    emoji_prefs: EmojiPrefs,
    display: DisplayPrefs,
    pub calls: calls::Calls,
    _pump: Task<()>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct EmojiPrefs {
    recent: Vec<String>,
    tone: Option<u8>,
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct DisplayPrefs {
    compact: bool,
    account_colors: HashMap<AccountId, u32>,
    /// How much larger than normal the interface is drawn, if zoomed.
    zoom: Option<f32>,
    theme: crate::theme::ThemeChoice,
}

impl EventEmitter<ChatEvent> for ChatState {}

impl ChatState {
    pub fn new(storage: Storage, cx: &mut Context<Self>) -> Self {
        Self::on_device(storage, false, None, cx)
    }

    /// With `can_scan_qr`, the platform scans QR codes, so verifications
    /// offer to scan the other side's code. With `follow_location`, the
    /// user can share where they go.
    pub fn on_device(
        storage: Storage,
        can_scan_qr: bool,
        follow_location: Option<caelum_core::LocationFollower>,
        cx: &mut Context<Self>,
    ) -> Self {
        let runtime = Runtime::new().expect("cannot start network runtime");
        let (tx, rx) = async_channel::unbounded::<(AccountId, BackendEvent)>();
        let pump = cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                // Apply everything already queued in one update, so a burst of
                // events costs one render.
                let mut batch = vec![first];
                while let Ok(next) = rx.try_recv() {
                    batch.push(next);
                }
                let alive = this.update(cx, |state, cx| {
                    for (account, event) in batch {
                        state.apply(account, event, cx);
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let drafts = crate::drafts::Drafts::load(storage.root().join("drafts.json"));
        let emoji_prefs = caelum_core::fs::read(storage.root().join("emoji.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let display: DisplayPrefs = caelum_core::fs::read(storage.root().join("display.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if let Some(factor) = display.zoom {
            crate::zoom::set_factor(factor);
        }
        if display.theme != Default::default() {
            crate::theme::choose(display.theme, cx);
        }
        let mut state = Self {
            display,
            runtime,
            storage,
            events: tx,
            accounts: Vec::new(),
            active_account: None,
            active_conversation: None,
            thread: None,
            thread_list: None,
            error: None,
            notice: None,
            marked_read: None,
            window_active: true,
            open_when_listed: None,
            previews: HashMap::new(),
            downloads: HashMap::new(),
            saving: HashMap::new(),
            notified: HashSet::new(),
            can_scan_qr: Arc::new(can_scan_qr.into()),
            follow_location,
            camera_check: None,
            camera_asked: false,
            drafts,
            space: None,
            space_rooms: None,
            before_page: None,
            previewed: None,
            room_form: None,
            search: None,
            directory: None,
            list_filter: ListFilter::All,
            background: None,
            link_previews: HashMap::new(),
            emoji_prefs,
            calls: Default::default(),
            _pump: pump,
        };
        for stored in state.storage.load_accounts() {
            state.start(
                stored.id,
                stored.protocol,
                stored.user_id,
                StartMode::Restore,
            );
        }
        state.active_account = state.accounts.first().map(|a| a.id.clone());
        // Files left from saves the app did not finish.
        let _ = caelum_core::fs::remove_dir_all(state.staging_dir());
        state
    }

    /// Whether there is a camera to scan QR codes with.
    pub(crate) fn can_scan_qr(&self) -> bool {
        self.can_scan_qr.load(Ordering::Relaxed)
    }

    /// Has [`Self::look_for_camera`] ask `check`, and does.
    pub(crate) fn follow_camera(&mut self, check: crate::CameraCheck, cx: &mut Context<Self>) {
        self.camera_check = Some(check);
        self.look_for_camera(cx);
    }

    /// Finds out whether a camera came or went.
    pub(crate) fn look_for_camera(&mut self, cx: &mut Context<Self>) {
        let Some(check) = self.camera_check.clone().filter(|_| !self.camera_asked) else {
            return;
        };
        self.camera_asked = true;
        let asked = cx.background_executor().spawn(async move { check() });
        cx.spawn(async move |this, cx| {
            let there = asked.await;
            let _ = this.update(cx, |chat, cx| {
                chat.camera_asked = false;
                if chat.can_scan_qr.swap(there, Ordering::Relaxed) != there {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The text written and not sent in a conversation or thread.
    pub fn draft(&self, key: &crate::drafts::DraftKey) -> Option<&str> {
        self.drafts.get(key)
    }

    /// Keeps the text written in a conversation or thread, or forgets it
    /// when empty.
    pub fn set_draft(&mut self, key: crate::drafts::DraftKey, text: &str) {
        // A logout can notify the composer after the drafts have been removed.
        if self.account(&key.0).is_some() {
            self.drafts.set(key, text);
        }
    }

    /// Where the composer writes now: the open conversation, or its open
    /// thread.
    pub fn draft_key(&self) -> Option<crate::drafts::DraftKey> {
        Some((
            self.active_account.clone()?,
            self.active_conversation.clone()?,
            self.thread_root(),
        ))
    }

    fn staging_dir(&self) -> PathBuf {
        self.storage.root().join("saving")
    }

    /// Where attachments are kept once downloaded to play or open.
    pub fn media_dir(&self) -> PathBuf {
        self.storage.root().join("media")
    }

    /// Where voice messages are recorded before they are sent.
    pub fn recordings_dir(&self) -> PathBuf {
        self.storage.root().join("recordings")
    }

    /// A new file to record a voice message into, with this extension.
    pub fn recording_path(&self, extension: &str) -> std::io::Result<PathBuf> {
        let dir = self.recordings_dir();
        caelum_core::fs::create_dir_all(&dir)?;
        // No spaces: XMPP servers put the name in the upload's URL.
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        Ok(dir.join(format!("voice-message-{stamp}.{extension}")))
    }

    /// A new path to save a file at before the platform moves it to the
    /// user's downloads.
    pub fn staging_path(&self) -> std::io::Result<PathBuf> {
        let dir = self.staging_dir();
        caelum_core::fs::create_dir_all(&dir)?;
        let stamp = web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        Ok(dir.join(stamp.to_string()))
    }

    /// Shows `text` for a few seconds.
    pub fn set_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.notice = Some(text.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(NOTICE_SHOWN).await;
            let _ = this.update(cx, |chat, cx| {
                if chat.notice.as_ref() == Some(&text) {
                    chat.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        cx.notify();
    }

    /// Starts signing in a new account. Progress arrives as `ChatEvent`s.
    pub fn sign_in(&mut self, request: LoginRequest, cx: &mut Context<Self>) {
        let id = AccountId::generate(request.protocol);
        let protocol = request.protocol;
        let user = request.user.trim().to_owned();
        self.start(id, protocol, user, StartMode::Login(request));
        cx.notify();
    }

    pub fn sign_in_with_qr(&mut self, code: Vec<u8>, cx: &mut Context<Self>) {
        let protocol = caelum_core::app().protocol;
        let id = AccountId::generate(protocol);
        self.start(id, protocol, String::new(), StartMode::QrLogin(code));
        cx.notify();
    }

    /// Passes on the digits that the device which scanned the sign-in code
    /// shows.
    pub fn sign_in_digits(&mut self, digits: u8) {
        for account in self.accounts.iter().filter(|a| a.signing_in) {
            account.send(BackendCommand::SignInDigits(digits));
        }
    }

    /// Stops the sign-in in progress, if any.
    pub fn cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        let pending: Vec<AccountId> = self
            .accounts
            .iter()
            .filter(|a| a.signing_in)
            .map(|a| a.id.clone())
            .collect();
        for id in pending {
            if let Some(account) = self.account(&id) {
                account.send(BackendCommand::Shutdown);
            }
            self.remove_account(&id, cx);
        }
        cx.notify();
    }

    fn start(&mut self, id: AccountId, protocol: Protocol, user_id: String, mode: StartMode) {
        let signing_in = !matches!(mode, StartMode::Restore);
        let (handle, mut ctx) =
            account_channels(id.clone(), mode, self.events.clone(), self.storage.clone());
        ctx.can_scan_qr = self.can_scan_qr.clone();
        ctx.follow_location = self.follow_location.clone();
        let task = self.runtime.spawn(caelum_core::run_account(ctx));
        if !self.window_active {
            handle.send(BackendCommand::SetInForeground(false));
        }
        self.accounts.push(Account {
            id,
            protocol,
            user_id,
            connection: Connection::Connecting,
            status: String::new(),
            signing_in,
            conversations: ConversationList::default(),
            timelines: Timelines::default(),
            encryption: None,
            grant_ways: Default::default(),
            verification: None,
            verification_with: VerificationPeer::OwnDevice,
            recovery: RecoveryTask::Idle,
            security: HashMap::new(),
            details: HashMap::new(),
            identity_changes: HashMap::new(),
            member_matches: None,
            members: HashMap::new(),
            avatar: None,
            display_name: None,
            avatars: HashMap::new(),
            asked_avatars: Default::default(),
            spaces: Vec::new(),
            devices: None,
            sign_out_needs: None,
            addresses: None,
            linking: Linking::default(),
            ignored: Vec::new(),
            mutual_rooms: HashMap::new(),
            image_packs: HashMap::new(),
            makes_packs: HashSet::new(),
            replaced_packs: HashMap::new(),
            adding_pack: None,
            account_page: None,
            open_page: None,
            password_changed: None,
            delete_failed: None,
            key_file: None,
            presence: None,
            private_receipts: false,
            loads_history: false,
            notify_defaults: None,
            unread_threads: HashSet::new(),
            live_shares: Vec::new(),
            pinned: HashMap::new(),
            user_matches: None,
            handle,
            task: Some(task),
        });
    }

    pub fn account(&self, id: &AccountId) -> Option<&Account> {
        self.accounts.iter().find(|a| &a.id == id)
    }

    fn account_mut(&mut self, id: &AccountId) -> Option<&mut Account> {
        self.accounts.iter_mut().find(|a| &a.id == id)
    }

    /// Whether this conversation is the one being shown.
    pub fn is_open(&self, account: &AccountId, conversation: &ConversationId) -> bool {
        self.active_account.as_ref() == Some(account)
            && self.active_conversation.as_ref() == Some(conversation)
    }

    pub fn active(&self) -> Option<&Account> {
        self.active_account.as_ref().and_then(|id| self.account(id))
    }

    /// What the active account can do, or nothing without one.
    pub fn capabilities(&self) -> Capabilities {
        self.active()
            .map_or(Capabilities::NONE, |a| a.protocol.capabilities())
    }

    /// Accounts that finished signing in, for the account switcher.
    pub fn signed_in(&self) -> impl Iterator<Item = &Account> {
        self.accounts.iter().filter(|a| !a.signing_in)
    }

    /// The open conversation's timeline, or its open thread's.
    pub fn active_timeline(&self) -> Option<&Timeline> {
        let account = self.active()?;
        let conversation = self.active_conversation.as_ref()?;
        match &self.thread {
            Some(thread) => Some(&thread.timeline),
            None => account.timelines.get(conversation),
        }
    }

    pub fn list_threads(&mut self, more: bool, cx: &mut Context<Self>) {
        if more
            && self
                .thread_list
                .as_ref()
                .is_none_or(|list| list.loading || !list.more)
        {
            return;
        }
        self.send_to_open(|conversation| ThreadCommand::ListThreads { conversation, more });
        let list = self.thread_list.get_or_insert_default();
        list.loading = true;
        list.error = None;
        cx.notify();
    }

    /// Shows the thread the message `root` starts (or would start) in
    /// place of the conversation's timeline.
    pub fn open_thread(&mut self, root: String, cx: &mut Context<Self>) {
        self.thread_list = None;
        if self.thread.as_ref().is_some_and(|t| t.root == root) {
            return;
        }
        let (Some(account_id), Some(conversation)) = (
            self.active_account.clone(),
            self.active_conversation.clone(),
        ) else {
            return;
        };
        let Some(account) = self.account(&account_id) else {
            return;
        };
        account.send(ThreadCommand::OpenThread {
            conversation: conversation.clone(),
            root: root.clone(),
        });
        // A thread's timeline starts out with what was cached.
        account.send(ThreadCommand::LoadOlderInThread(conversation.clone()));
        let mut timeline = Timeline::default();
        timeline.loading_older = true;
        if self.window_active {
            self.dismiss_notification(&account_id, &conversation, Some(root.clone()), cx);
        }
        self.thread = Some(OpenThread {
            root,
            timeline,
            followed: None,
        });
        self.marked_read = None;
        self.previews.clear();
        self.downloads.clear();
        cx.emit(ChatEvent::TimelineChanged(
            account_id.clone(),
            conversation.clone(),
        ));
        self.request_previews(&account_id, &conversation);
        cx.notify();
    }

    /// Has the open thread, in this conversation, show the receipts of its
    /// messages, which come for those of the conversation.
    pub(super) fn show_receipts_in_thread(
        &mut self,
        account: &AccountId,
        conversation: &ConversationId,
    ) {
        let known = self
            .accounts
            .iter()
            .find(|a| a.id == *account)
            .and_then(|a| a.timelines.get(conversation));
        if let Some((thread, known)) = self.thread.as_mut().zip(known) {
            thread.timeline.copy_receipts(known);
        }
    }

    /// Back from the open thread to its conversation.
    pub fn close_thread(&mut self, cx: &mut Context<Self>) {
        let list_open = self.thread_list.take().is_some();
        let thread_open = self.thread.take().is_some();
        if !list_open && !thread_open {
            return;
        }
        let (Some(account_id), Some(conversation)) = (
            self.active_account.clone(),
            self.active_conversation.clone(),
        ) else {
            return;
        };
        if list_open {
            self.send_to_open(ThreadCommand::CloseThreadList);
        }
        if thread_open {
            self.send_to_open(ThreadCommand::CloseThread);
            self.marked_read = None;
            self.previews.clear();
            self.downloads.clear();
            cx.emit(ChatEvent::TimelineChanged(
                account_id.clone(),
                conversation.clone(),
            ));
            self.request_previews(&account_id, &conversation);
        }
        self.mark_new_messages_read(&account_id, &conversation);
        if self.window_active {
            self.dismiss_notification(&account_id, &conversation, None, cx);
        }
        cx.notify();
    }

    /// Has the open thread's replies notify the user, or no longer.
    pub fn follow_thread(&self, follow: bool) {
        if let Some(root) = self.thread_root() {
            self.send_to_open(|conversation| ThreadCommand::FollowThread {
                conversation,
                root,
                follow,
            });
        }
    }

    /// Whether the open conversation has threads with unseen replies.
    pub fn has_unread_threads(&self) -> bool {
        self.active_account
            .as_ref()
            .and_then(|id| self.account(id))
            .zip(self.active_conversation.as_ref())
            .is_some_and(|(account, id)| {
                account.unread_threads.contains(id)
                    || account
                        .conversations
                        .get(id)
                        .is_some_and(|c| !c.thread_unread.is_empty())
            })
    }

    /// The open thread's first message, to send in it.
    pub(crate) fn thread_root(&self) -> Option<String> {
        self.thread.as_ref().map(|t| t.root.clone())
    }

    pub fn select_account(&mut self, id: AccountId, cx: &mut Context<Self>) {
        if self.active_account.as_ref() != Some(&id) {
            self.close_conversation(cx);
            self.active_account = Some(id);
            self.space = None;
            self.space_rooms = None;
            self.previewed = None;
            self.room_form = None;
            self.directory = None;
            self.before_page = None;
            self.list_filter = ListFilter::All;
            cx.notify();
        }
    }

    /// The conversations the list shows: all of the active account's, or
    /// those of the chosen space.
    pub fn listed(&self) -> impl Iterator<Item = &Conversation> {
        let account = self.active();
        let space = self
            .space
            .as_ref()
            .and_then(|id| account?.spaces.iter().find(|s| &s.id == id));
        let filter = self.list_filter.clone();
        let shown = move |c: &&Conversation| {
            space.is_none_or(|s| s.rooms.contains(&c.id))
                && match &filter {
                    ListFilter::All => true,
                    ListFilter::Unread => c.looks_unread() || c.invite.is_some(),
                    ListFilter::Tag(tag) => c.tags.contains(tag),
                    ListFilter::LowPriority => c.low_priority,
                }
        };
        let items = account.map_or(&[][..], |a| a.conversations.items());
        // Invitations and contact requests wait for an answer at the top,
        // then favourites; low priority ones come last.
        let rank = |c: &Conversation| {
            if c.invite.is_some() || c.contact_request {
                0
            } else if c.favourite {
                1
            } else if c.low_priority {
                3
            } else {
                2
            }
        };
        let mut listed: Vec<&Conversation> = items.iter().filter(shown).collect();
        // Stable: each rank keeps the list's own order.
        listed.sort_by_key(|c| rank(c));
        listed.into_iter()
    }

    /// Shows only the conversations `filter` picks.
    pub fn set_list_filter(&mut self, filter: ListFilter, cx: &mut Context<Self>) {
        self.list_filter = filter;
        cx.notify();
    }

    /// The user's own groups, from all the active account's conversations.
    pub fn tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = self
            .active()
            .map(|a| {
                a.conversations
                    .items()
                    .iter()
                    .flat_map(|c| c.tags.iter().cloned())
                    .collect()
            })
            .unwrap_or_default();
        tags.sort();
        tags.dedup();
        tags
    }

    /// Shows only the conversations of `space`, or all with `None`.
    pub fn select_space(&mut self, space: Option<ConversationId>, cx: &mut Context<Self>) {
        self.space = space;
        cx.notify();
    }

    /// Whether rooms to join show, a space's or a server's, in the place of
    /// a conversation.
    pub fn page_open(&self) -> bool {
        self.space_rooms.is_some() || self.directory.is_some()
    }

    /// Closes the open conversation for a page to take its place, until the
    /// page closes.
    fn make_room_for_page(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.active_conversation.clone() {
            self.close_conversation(cx);
            self.before_page = Some(open);
        }
    }

    /// Closes the page of rooms, and says which conversation it took the
    /// place of.
    pub fn close_page(&mut self, cx: &mut Context<Self>) -> Option<ConversationId> {
        self.space_rooms = None;
        self.directory = None;
        cx.notify();
        let account = self.active()?;
        let before = self.before_page.as_ref()?;
        let still_there = account.conversations.get(before).is_some();
        self.before_page.take().filter(|_| still_there)
    }

    /// Loads more of the rooms on the page.
    pub fn more_of_page(&mut self, cx: &mut Context<Self>) {
        match self.space_rooms.is_some() {
            true => self.more_space_rooms(cx),
            false => self.more_directory(cx),
        }
    }

    /// Lists the rooms of `space`, joined or not.
    pub fn browse_space(&mut self, space: ConversationId, cx: &mut Context<Self>) {
        self.make_room_for_page(cx);
        self.directory = None;
        if let Some(account) = self.active() {
            account.send(RoomCommand::ListSpaceRooms {
                space: space.clone(),
                more: false,
            });
        }
        self.space_rooms = Some(SpaceRooms {
            space,
            rooms: Vec::new(),
            loading: true,
            more: false,
            error: None,
            edit: None,
        });
        cx.notify();
    }

    /// Loads more of the rooms of the space being browsed.
    fn more_space_rooms(&mut self, cx: &mut Context<Self>) {
        let Some(listing) = self.space_rooms.as_mut() else {
            return;
        };
        listing.loading = true;
        let space = listing.space.clone();
        if let Some(account) = self.active() {
            account.send(RoomCommand::ListSpaceRooms { space, more: true });
        }
        cx.notify();
    }

    /// Opens or closes a way to change the space being browsed.
    pub fn toggle_space_edit(&mut self, edit: SpaceEdit, cx: &mut Context<Self>) {
        if let Some(listing) = self.space_rooms.as_mut() {
            listing.edit = (listing.edit != Some(edit)).then_some(edit);
        }
        cx.notify();
    }

    /// Moves a room of the space being browsed one up or down.
    pub fn move_space_room(&mut self, room: &ConversationId, up: bool, cx: &mut Context<Self>) {
        let Some(listing) = self.space_rooms.as_mut() else {
            return;
        };
        let Some(from) = listing.rooms.iter().position(|r| r.id == *room) else {
            return;
        };
        let to = match up {
            true => from.checked_sub(1),
            false => Some(from + 1).filter(|to| *to < listing.rooms.len()),
        };
        let Some(to) = to else { return };
        // Shown at once; the backend lists them again after.
        listing.rooms.swap(from, to);
        let command = RoomCommand::MoveInSpace {
            space: listing.space.clone(),
            room: room.clone(),
            after: to.checked_sub(1).map(|ix| listing.rooms[ix].id.clone()),
        };
        self.send_active(command);
        cx.notify();
    }

    /// Suggests a room of the space being browsed, or no longer.
    pub fn suggest_space_room(
        &mut self,
        room: &ConversationId,
        suggested: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(listing) = self.space_rooms.as_mut() else {
            return;
        };
        if let Some(listed) = listing.rooms.iter_mut().find(|r| r.id == *room) {
            listed.suggested = suggested;
        }
        let command = RoomCommand::SetSuggested {
            space: listing.space.clone(),
            room: room.clone(),
            suggested,
        };
        self.send_active(command);
        cx.notify();
    }

    /// The user's own rooms and spaces that the space being browsed does
    /// not list, by name.
    pub fn rooms_outside_space(&self) -> Vec<(ConversationId, String)> {
        let (Some(account), Some(listing)) = (self.active(), &self.space_rooms) else {
            return Vec::new();
        };
        let rooms = account
            .conversations
            .items()
            .iter()
            .filter(|c| c.kind == caelum_core::ConversationKind::Group && !c.pending())
            .map(|c| (c.id.clone(), c.name.clone()));
        let spaces = account
            .spaces
            .iter()
            .map(|s| (s.id.clone(), s.name.clone()));
        let mut outside: Vec<_> = rooms
            .chain(spaces)
            .filter(|(id, _)| {
                *id != listing.space && !listing.rooms.iter().any(|room| room.id == *id)
            })
            .collect();
        outside.sort_by_key(|(id, name)| (name.to_lowercase(), id.clone()));
        outside.dedup_by(|a, b| a.0 == b.0);
        outside
    }

    /// Shows the search of the open conversation.
    pub fn open_search(&mut self, cx: &mut Context<Self>) {
        if self.active_conversation.is_some() && self.search.is_none() {
            self.search = Some(Search::default());
            cx.notify();
        }
    }

    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        self.stop_searching(cx);
        self.search = None;
        cx.notify();
    }

    /// Searches the open conversation for `query`.
    pub fn search(&mut self, query: String, cx: &mut Context<Self>) {
        self.stop_searching(cx);
        let query = query.trim().to_owned();
        self.search = Some(Search {
            loading: !query.is_empty(),
            query: query.clone(),
            ..Search::default()
        });
        if !query.is_empty() {
            self.send_to_open(|conversation| ConversationCommand::Search {
                conversation,
                query,
            });
        }
        cx.notify();
    }

    /// Goes on with the search through older history than the device holds.
    pub fn search_further(&mut self, cx: &mut Context<Self>) {
        let Some(search) = self
            .search
            .as_mut()
            .filter(|s| !s.further && !s.loading && !s.query.is_empty())
        else {
            return;
        };
        search.further = true;
        search.error = None;
        let query = search.query.clone();
        let known = search.messages.iter().map(|m| m.id.clone()).collect();
        self.send_to_open(|conversation| ConversationCommand::SearchFurther {
            conversation,
            query,
            known,
        });
        cx.notify();
    }

    /// Stops [`Self::search_further`], keeping what it found.
    pub fn stop_searching(&mut self, cx: &mut Context<Self>) {
        if let Some(search) = self.search.as_mut().filter(|s| s.further) {
            search.further = false;
            self.send_to_open(ConversationCommand::StopSearch);
            cx.notify();
        }
    }

    /// Votes in a poll of the open conversation, replacing the user's vote.
    pub fn vote(&mut self, message_id: String, answers: Vec<String>) {
        self.send_to_open(|conversation| MessageCommand::VotePoll {
            conversation,
            message_id,
            answers,
        });
    }

    /// Ends a poll the user started.
    pub fn end_poll(&mut self, message_id: String) {
        self.send_to_open(|conversation| MessageCommand::EndPoll {
            conversation,
            message_id,
        });
    }

    /// What `url`, in a message of the open conversation, shows.
    pub fn link_preview(&self, url: &str) -> Option<&LinkPreview> {
        let key = (
            self.active_account.clone()?,
            self.active_conversation.clone()?,
            url.to_owned(),
        );
        self.link_previews.get(&key)
    }

    /// Loads what `url` shows, which the user asked for.
    pub fn show_link_preview(&mut self, url: String) {
        let (Some(account), Some(conversation)) = (
            self.active_account.clone(),
            self.active_conversation.clone(),
        ) else {
            return;
        };
        self.link_previews.insert(
            (account, conversation.clone(), url.clone()),
            LinkPreview::Loading,
        );
        self.send_to_open(|conversation| MediaCommand::FetchLinkPreview {
            conversation,
            url,
            asked: true,
        });
    }

    pub fn open_conversation(&mut self, conversation: ConversationId, cx: &mut Context<Self>) {
        self.open_room(conversation, true, cx);
    }

    fn open_room(&mut self, conversation: ConversationId, show_main: bool, cx: &mut Context<Self>) {
        if self.active_conversation.as_ref() == Some(&conversation) {
            self.close_thread(cx);
            return;
        }
        self.close_conversation(cx);
        let window_active = self.window_active && show_main;
        let Some(account_id) = self.active_account.clone() else {
            return;
        };
        let Some(account) = self.account_mut(&account_id) else {
            return;
        };
        account.send(ConversationCommand::OpenConversation(conversation.clone()));
        if window_active {
            account.send(ConversationCommand::MarkRead(conversation.clone()));
        }
        let shown = window_active.then(|| (account_id.clone(), conversation.clone()));
        let timeline = account.timelines.entry(conversation.clone());
        if account.protocol.capabilities().fresh_timelines {
            // Closing a Matrix room destroys its SDK timeline. Its replacement
            // starts with a fresh window, even after we reached the start.
            timeline.at_start = false;
            // The live timeline starts with only what sync delivered; fetch a
            // page of history so the view is not nearly empty.
            timeline.loading_older = true;
            account.send(ConversationCommand::LoadOlder(conversation.clone()));
        }
        if window_active && let Some(mut c) = account.conversations.get(&conversation).cloned() {
            c.unread = c.thread_unread.values().sum();
            // Reading it answers the mark the user put on it.
            if c.marked_unread {
                c.marked_unread = false;
                account.send(ConversationCommand::SetMarkedUnread {
                    conversation: conversation.clone(),
                    unread: false,
                });
            }
            account.conversations.upsert(c);
        }
        // Unless the window has focus, the conversation is marked read
        // once it does.
        self.marked_read = account
            .timelines
            .get(&conversation)
            .and_then(|t| t.messages().last())
            .filter(|_| window_active)
            .map(|m| m.id.clone());
        self.active_conversation = Some(conversation.clone());
        self.request_previews(&account_id, &conversation);
        if let Some((account, conversation)) = shown {
            self.dismiss_notification(&account, &conversation, None, cx);
        }
        cx.emit(ChatEvent::TimelineChanged(account_id, conversation));
        cx.notify();
    }

    /// Has the account's server push to `endpoint`, or stop with `None`.
    pub fn set_push(&self, account: &AccountId, endpoint: Option<PushEndpoint>) {
        if let Some(account) = self.account(account) {
            account.handle.send(BackendCommand::SetPush(endpoint));
        }
    }

    /// The user activated a notification: open its conversation.
    pub fn notification_opened(
        &mut self,
        account: AccountId,
        conversation: ConversationId,
        thread: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.account(&account).is_none() {
            return;
        }
        if self.active_account.as_ref() != Some(&account) {
            self.select_account(account.clone(), cx);
        }
        // That of a call names no thread.
        let thread = thread.filter(|t| caelum_core::called(t).is_none());
        self.open_when_listed = Some((account, conversation, thread));
        self.open_ready_conversation(cx);
    }

    /// The user pressed Mark as read on a notification: mark what it was
    /// about read, leaving the open conversation as it is.
    pub fn notification_mark_read(
        &mut self,
        account: AccountId,
        conversation: ConversationId,
        thread: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = self.account(&account) else {
            return;
        };
        handle.send(ConversationCommand::MarkNotificationRead {
            conversation: conversation.clone(),
            thread: thread.clone(),
        });
        self.dismiss_notification(&account, &conversation, thread, cx);
    }

    /// Marks a conversation of the active account read without opening it.
    pub fn mark_conversation_read(&mut self, id: &ConversationId, cx: &mut Context<Self>) {
        let Some(account) = self.active() else {
            return;
        };
        let marked = account
            .conversations
            .get(id)
            .is_some_and(|c| c.marked_unread);
        if marked {
            account.send(ConversationCommand::SetMarkedUnread {
                conversation: id.clone(),
                unread: false,
            });
        }
        self.notification_mark_read(account.id.clone(), id.clone(), None, cx);
    }

    /// The user answered a notification from the notification itself.
    pub fn notification_reply(
        &mut self,
        account: AccountId,
        conversation: ConversationId,
        thread: Option<String>,
        body: String,
        cx: &mut Context<Self>,
    ) {
        let body = body.trim();
        if body.is_empty() {
            return;
        }
        let Some(handle) = self.account(&account) else {
            return;
        };
        handle.send(ConversationCommand::ReplyToNotification {
            conversation: conversation.clone(),
            thread: thread.clone(),
            body: body.to_owned(),
        });
        self.dismiss_notification(&account, &conversation, thread, cx);
    }

    /// Chooses what in the open conversation notifies the user.
    pub fn set_notify(&mut self, level: NotifyLevel) {
        self.send_to_open(|conversation| ConversationCommand::SetNotify {
            conversation,
            level,
        });
    }

    /// Shows a notification, unless its conversation is in front.
    fn notify(&mut self, account: AccountId, notification: Notification, cx: &mut Context<Self>) {
        let in_front = self.window_active
            && self.active_account.as_ref() == Some(&account)
            && self.active_conversation.as_ref() == Some(&notification.conversation)
            && self.thread_list.is_none()
            && self.thread_root() == notification.thread;
        if !in_front {
            self.show_notification(account, notification, cx);
        }
    }

    fn show_notification(
        &mut self,
        account: AccountId,
        notification: Notification,
        cx: &mut Context<Self>,
    ) {
        self.notified.insert((
            account.clone(),
            notification.conversation.clone(),
            notification.thread.clone(),
        ));
        cx.emit(ChatEvent::Notify(account, notification));
    }

    fn dismiss_notification(
        &mut self,
        account: &AccountId,
        conversation: &ConversationId,
        thread: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self
            .notified
            .remove(&(account.clone(), conversation.clone(), thread.clone()))
            // Android may still show an alert posted by the background
            // service before this UI session started.
            || cfg!(target_os = "android")
        {
            cx.emit(ChatEvent::DismissNotification(
                account.clone(),
                conversation.clone(),
                thread,
            ));
        }
    }

    pub fn take_notified(&mut self) -> Vec<(AccountId, ConversationId, Option<String>)> {
        self.notified.drain().collect()
    }

    pub fn close_conversation(&mut self, cx: &mut Context<Self>) {
        self.set_typing(false);
        // The backend closes the thread with its conversation.
        self.thread = None;
        self.thread_list = None;
        if let (Some(conversation), Some(account)) =
            (self.active_conversation.take(), self.active())
        {
            account.send(ConversationCommand::CloseConversation(conversation));
        }
        self.before_page = None;
        self.marked_read = None;
        self.previews.clear();
        self.downloads.clear();
        self.search = None;
        cx.notify();
    }

    /// Sends a command about the open conversation to its account.
    fn send_to_open<C: Into<BackendCommand>>(&self, command: impl FnOnce(ConversationId) -> C) {
        if let (Some(account), Some(conversation)) = (self.active(), &self.active_conversation) {
            account.send(command(conversation.clone()));
        }
    }

    pub fn send_text(&mut self, body: String, reply_to: Option<String>, mentions: Vec<Member>) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| MessageCommand::SendText {
            conversation,
            body,
            reply_to,
            mentions,
            thread,
        });
    }

    /// Looks up members of the open group conversation to mention.
    pub fn find_members(&mut self, query: String) {
        self.send_to_open(|conversation| RoomCommand::FindMembers {
            conversation,
            query,
        });
    }

    /// The members found in the open conversation for `query`, once the
    /// backend has answered.
    pub fn member_matches(&self, query: &str) -> &[Member] {
        self.active()
            .and_then(|account| account.member_matches.as_ref())
            .filter(|(conversation, found_for, _)| {
                Some(conversation) == self.active_conversation.as_ref() && found_for == query
            })
            .map_or(&[], |(_, _, members)| members.as_slice())
    }

    /// Asks for everyone in the open conversation, for its details.
    pub fn list_members(&mut self) {
        self.send_to_open(RoomCommand::ListMembers);
    }

    /// Everyone in the open conversation, once listed.
    pub fn open_members(&self) -> Option<&[Member]> {
        let conversation = self.active_conversation.as_ref()?;
        self.active()?.members.get(conversation).map(Vec::as_slice)
    }

    pub(crate) fn compact(&self) -> bool {
        self.display.compact
    }

    pub(crate) fn toggle_compact(&mut self, cx: &mut Context<Self>) {
        self.display.compact = !self.display.compact;
        self.save_display();
        cx.notify();
    }

    pub(crate) fn theme(&self) -> crate::theme::ThemeChoice {
        self.display.theme
    }

    pub(crate) fn set_theme(&mut self, choice: crate::theme::ThemeChoice, cx: &mut Context<Self>) {
        self.display.theme = choice;
        self.save_display();
        crate::theme::choose(choice, cx);
        cx.notify();
    }

    /// Keeps the zoom factor for the next start.
    pub(crate) fn save_zoom(&mut self, factor: f32) {
        self.display.zoom = (factor != 1.).then_some(factor);
        self.save_display();
    }

    pub(crate) fn account_color(&self, id: &AccountId) -> Option<u32> {
        self.display.account_colors.get(id).copied()
    }

    pub(crate) fn set_account_color(
        &mut self,
        id: AccountId,
        color: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        if let Some(color) = color {
            self.display.account_colors.insert(id, color);
        } else {
            self.display.account_colors.remove(&id);
        }
        self.save_display();
        cx.notify();
    }

    fn save_display(&self) {
        let path = self.storage.root().join("display.json");
        if let Err(error) = serde_json::to_vec(&self.display)
            .map_err(std::io::Error::other)
            .and_then(|bytes| caelum_core::fs::write(&path, bytes))
        {
            log::warn!("could not save {}: {error}", path.display());
        }
    }

    /// The emojis the user picked lately, most recent first.
    pub fn recent_emoji(&self) -> &[String] {
        &self.emoji_prefs.recent
    }

    /// The skin tone the user picked for emojis that have them, if any:
    /// 1 (light) to 5 (dark).
    pub fn skin_tone(&self) -> Option<u8> {
        self.emoji_prefs.tone
    }

    pub fn set_skin_tone(&mut self, tone: Option<u8>, cx: &mut Context<Self>) {
        self.emoji_prefs.tone = tone;
        self.save_emoji_prefs();
        cx.notify();
    }

    /// Puts `emoji` first among the recent ones.
    pub fn used_emoji(&mut self, emoji: &str) {
        const KEPT: usize = 24;
        let recent = &mut self.emoji_prefs.recent;
        recent.retain(|e| e != emoji);
        recent.insert(0, emoji.to_owned());
        recent.truncate(KEPT);
        self.save_emoji_prefs();
    }

    fn save_emoji_prefs(&self) {
        let path = self.storage.root().join("emoji.json");
        match serde_json::to_vec(&self.emoji_prefs) {
            Ok(bytes) => {
                if let Err(e) = caelum_core::fs::write(&path, bytes) {
                    log::warn!("could not save {}: {e}", path.display());
                }
            }
            Err(e) => log::warn!("could not encode the emoji choices: {e}"),
        }
    }

    /// Sends a file. Its caption may be empty; `mentions` are those in it.
    pub fn send_file(
        &mut self,
        path: PathBuf,
        caption: String,
        reply_to: Option<String>,
        mentions: Vec<Member>,
    ) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| MessageCommand::SendFile {
            conversation,
            path,
            caption,
            reply_to,
            mentions,
            thread,
        });
    }

    pub fn create_poll(&mut self, poll: caelum_core::NewPoll) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| MessageCommand::CreatePoll {
            conversation,
            poll,
            thread,
        });
    }

    /// Changes a poll the user started.
    pub fn edit_poll(&mut self, message_id: String, poll: caelum_core::NewPoll) {
        self.send_to_open(|conversation| MessageCommand::EditPoll {
            conversation,
            message_id,
            poll,
        });
    }

    /// Shares a place, the user's `own` if they are there.
    pub fn send_location(&mut self, location: caelum_core::Location, own: bool) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| MessageCommand::SendLocation {
            conversation,
            location,
            own,
            thread,
        });
    }

    /// Shares where the user goes with the open conversation, for so long.
    pub fn start_live_location(&mut self, duration_ms: u64) {
        self.send_to_open(|conversation| MessageCommand::StartLiveLocation {
            conversation,
            duration_ms,
        });
    }

    pub fn stop_live_location(&mut self) {
        self.send_to_open(MessageCommand::StopLiveLocation);
    }

    /// The user's live location in the open conversation, while they share
    /// it.
    pub fn open_live_share(&self) -> Option<&caelum_core::LiveShare> {
        let id = self.active_conversation.as_ref()?;
        let shares = &self.active()?.live_shares;
        shares.iter().find(|share| share.conversation == *id)
    }

    /// Sends a voice message to where it was recorded.
    pub fn send_voice(
        &mut self,
        to: crate::drafts::DraftKey,
        path: PathBuf,
        duration_ms: u64,
        waveform: Vec<u16>,
    ) {
        let (account, conversation, thread) = to;
        if let Some(account) = self.account(&account) {
            account.send(MessageCommand::SendVoice {
                conversation,
                path,
                duration_ms,
                waveform,
                thread,
            });
        }
    }

    /// Downloads a message's attachment to `path`. With `early`, its start
    /// is used before the rest is here, where possible.
    pub fn save_media(&mut self, message_id: String, path: PathBuf, early: bool) {
        self.saving.insert(path.clone(), message_id.clone());
        self.send_to_open(|conversation| MediaCommand::SaveMedia {
            conversation,
            message_id,
            path,
            early,
        });
    }

    /// Gives the open conversation two sticker packs, all of `image`, as
    /// if the backend had sent them.
    #[cfg(any(test, feature = "demo"))]
    pub fn demo_stickers(&mut self, image: &[u8], cx: &mut Context<Self>) {
        let (Some(account), Some(conversation)) = (
            self.active_account.clone(),
            self.active_conversation.clone(),
        ) else {
            return;
        };
        let pack = |name: &str, count| ImagePack {
            id: name.to_owned(),
            name: name.to_owned(),
            avatar: None,
            can_edit: true,
            everywhere: None,
            images: (0..count)
                .map(|n| caelum_core::PackImage {
                    shortcode: format!("{name} {n}"),
                    body: name.to_owned(),
                    key: format!("sticker-{n}"),
                    emoticon: false,
                    sticker: true,
                })
                .collect(),
        };
        let packs = vec![pack("My stickers", 5), pack("Hills", 7)];
        let event = BackendEvent::Media(caelum_core::MediaEvent::ImagePacks {
            conversation,
            packs,
            can_create: true,
        });
        self.apply(account.clone(), event, cx);
        for n in 0..7 {
            let event = BackendEvent::Media(caelum_core::MediaEvent::Avatar {
                key: format!("sticker-{n}"),
                result: Ok(Arc::new(image.to_vec())),
            });
            self.apply(account.clone(), event, cx);
        }
    }

    /// Where the accounts and their secrets are kept.
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// Shows `image` for every image preview waiting in the open
    /// conversation, as if the backend had sent it.
    #[cfg(any(test, feature = "demo"))]
    pub fn demo_previews(&mut self, image: &[u8], cx: &mut Context<Self>) {
        let (Some(account), Some(conversation)) = (
            self.active_account.clone(),
            self.active_conversation.clone(),
        ) else {
            return;
        };
        for (id, preview) in &mut self.previews {
            // The sample is all there is of the demo's pictures.
            *preview = match Preview::decode(Arc::new(image.to_vec())) {
                Preview::Ready { image, size, .. } => Preview::Ready {
                    image,
                    size,
                    whole: true,
                },
                other => other,
            };
            cx.emit(ChatEvent::PreviewChanged(
                account.clone(),
                conversation.clone(),
                id.clone(),
            ));
        }
    }

    /// The image preview of a message in the open conversation.
    pub fn preview(&self, message_id: &str) -> Option<&Preview> {
        self.previews.get(message_id)
    }

    /// How far the attachment of a message in the open conversation has
    /// downloaded, while it does: bytes received, and the size where
    /// known.
    pub fn download(&self, message_id: &str) -> Option<(u64, Option<u64>)> {
        self.downloads.get(message_id).copied()
    }

    /// A save finished or failed: its download no longer shows.
    fn save_ended(&mut self, path: &std::path::Path) {
        if let Some(message_id) = self.saving.remove(path) {
            self.downloads.remove(&message_id);
        }
    }

    /// Loads a message's image at full size, for previews that were not
    /// loaded automatically or failed.
    pub fn load_media(&mut self, message_id: String) {
        self.previews.insert(message_id.clone(), Preview::Loading);
        self.send_to_open(|conversation| MediaCommand::FetchMedia {
            conversation,
            message_id,
            thumbnail: false,
        });
    }

    /// Asks for the previews of the open conversation's images that have
    /// none yet, and of its videos where they come with one.
    fn request_previews(&mut self, account: &AccountId, conversation: &ConversationId) {
        if self.active_account.as_ref() != Some(account)
            || self.active_conversation.as_ref() != Some(conversation)
        {
            return;
        }
        let Some(account) = self.account(account) else {
            return;
        };
        let Some(timeline) = self.active_timeline() else {
            return;
        };
        let videos = account.protocol.capabilities().video_thumbnails;
        let wanted = |m: &Message| {
            m.attachment.as_ref().is_some_and(|a| match a.kind {
                AttachmentKind::Image => true,
                AttachmentKind::Video => videos || a.has_thumbnail,
                _ => false,
            }) && matches!(
                m.state,
                MessageState::Sent | MessageState::Delivered | MessageState::Read
            ) && !self.previews.contains_key(&m.id)
        };
        let mut ids: Vec<String> = Vec::new();
        for message in timeline.messages() {
            if wanted(message) {
                ids.push(message.id.clone());
            }
            ids.extend(message.further_files().filter(&wanted).map(|file| file.id));
        }
        let wanted = ids;
        for message_id in &wanted {
            account.send(MediaCommand::FetchMedia {
                conversation: conversation.clone(),
                message_id: message_id.clone(),
                thumbnail: true,
            });
        }
        for message_id in wanted {
            self.previews.insert(message_id, Preview::Loading);
        }
        self.request_link_previews();
    }

    /// Asks what the links of the open conversation's messages show.
    fn request_link_previews(&mut self) {
        let (Some(account_id), Some(conversation)) = (
            self.active_account.clone(),
            self.active_conversation.clone(),
        ) else {
            return;
        };
        let Some(timeline) = self.active_timeline() else {
            return;
        };
        let links: Vec<String> = timeline
            .messages()
            .iter()
            .filter_map(message_link)
            .map(str::to_owned)
            .filter(|url| {
                !self.link_previews.contains_key(&(
                    account_id.clone(),
                    conversation.clone(),
                    url.clone(),
                ))
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let Some(account) = self.account(&account_id) else {
            return;
        };
        for url in &links {
            account.send(MediaCommand::FetchLinkPreview {
                conversation: conversation.clone(),
                url: url.clone(),
                asked: false,
            });
        }
        for url in links {
            self.link_previews.insert(
                (account_id.clone(), conversation.clone(), url),
                LinkPreview::Loading,
            );
        }
    }

    pub fn toggle_reaction(&mut self, message_id: String, key: String) {
        self.send_to_open(|conversation| MessageCommand::ToggleReaction {
            conversation,
            message_id,
            key,
        });
    }

    pub fn edit_message(&mut self, message_id: String, body: String) {
        self.send_to_open(|conversation| MessageCommand::EditMessage {
            conversation,
            message_id,
            body,
        });
    }

    /// The open conversation's encryption, if its protocol reports it.
    pub fn open_details(&self) -> Option<&ConversationDetails> {
        self.active()?
            .details
            .get(self.active_conversation.as_ref()?)
    }

    /// Creates a group chat on the active account; the backend reports it
    /// ready, and it opens.
    pub fn create_room(
        &mut self,
        name: String,
        private: bool,
        invite: Vec<String>,
        space: Option<ConversationId>,
    ) {
        self.send_active(RoomCommand::CreateRoom {
            name,
            private,
            invite,
            space,
        });
    }

    pub fn create_space(
        &mut self,
        name: String,
        private: bool,
        invite: Vec<String>,
        space: Option<ConversationId>,
    ) {
        self.send_active(RoomCommand::CreateSpace {
            name,
            private,
            invite,
            space,
        });
    }

    pub fn invite(&mut self, address: String) {
        self.send_to_open(|conversation| RoomCommand::Invite {
            conversation,
            address,
        });
    }

    pub fn rename(&mut self, name: String) {
        self.send_to_open(|conversation| RoomCommand::Rename { conversation, name });
    }

    pub fn set_nickname(&mut self, nickname: String) {
        self.send_to_open(|conversation| RoomCommand::SetNickname {
            conversation,
            nickname,
        });
    }

    pub fn set_topic(&mut self, topic: String) {
        self.send_to_open(|conversation| RoomCommand::SetTopic {
            conversation,
            topic,
        });
    }

    pub fn remove_contact(&mut self) {
        self.send_to_open(AccountCommand::RemoveContact);
    }

    /// The open room's pinned messages, as far as they loaded.
    pub fn open_pinned(&self) -> &[Message] {
        self.active()
            .zip(self.active_conversation.as_ref())
            .and_then(|(account, id)| account.pinned.get(id))
            .map_or(&[], Vec::as_slice)
    }

    /// Sends a command to the active account.
    pub fn send_active(&self, command: impl Into<BackendCommand>) {
        if let Some(account) = self.active() {
            account.send(command);
        }
    }

    /// Sends a command about the open conversation to its account.
    pub fn send_open<C: Into<BackendCommand>>(&self, command: impl FnOnce(ConversationId) -> C) {
        self.send_to_open(command);
    }

    /// Lists the sessions of an account, afresh.
    pub fn list_devices(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        if let Some(account) = self.account_mut(account) {
            account.devices = None;
            account.sign_out_needs = None;
            account.send(AccountCommand::ListDevices);
        }
        cx.notify();
    }

    /// Lists the addresses linked to an account, afresh.
    pub fn list_addresses(&mut self, account: &AccountId) {
        if let Some(account) = self.account_mut(account)
            && account.protocol.capabilities().linked_addresses
            // Else the server's page has them.
            && !matches!(account.account_page, Some(Some(_)))
        {
            account.send(AccountCommand::ListAddresses);
        }
    }

    /// Asks the server to link an address, or goes on with that.
    pub fn link_address(&mut self, account: &AccountId, command: AccountCommand) {
        if let Some(account) = self.account_mut(account) {
            account.linking.asked();
            account.send(command);
        }
    }

    /// Why an address cannot be linked, before asking the server.
    pub fn linking_failed(&mut self, account: &AccountId, reason: &str) {
        if let Some(account) = self.account_mut(account) {
            account.linking.failed(reason.to_owned());
        }
    }

    /// The page the backend asked to open for the account, once.
    pub fn take_open_page(&mut self, account: &AccountId) -> Option<String> {
        self.account_mut(account)?.open_page.take()
    }

    /// Forgets how the last password change and account deletion went.
    pub fn clear_account_results(&mut self, account: &AccountId) {
        if let Some(account) = self.account_mut(account) {
            account.password_changed = None;
            account.delete_failed = None;
            account.key_file = None;
        }
    }

    /// Writes the account's message keys to the file at `path`, or reads
    /// them from there (Matrix).
    pub fn transfer_keys(
        &mut self,
        account: &AccountId,
        export: bool,
        path: PathBuf,
        passphrase: String,
    ) {
        if let Some(account) = self.account_mut(account) {
            account.key_file = Some(KeyFile::Working);
            account.send(if export {
                EncryptionCommand::ExportKeys { path, passphrase }
            } else {
                EncryptionCommand::ImportKeys { path, passphrase }
            });
        }
    }

    /// Forgets that signing sessions out waits for the password or the
    /// browser.
    pub fn cancel_sign_out(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        if let Some(account) = self.account_mut(account) {
            account.sign_out_needs = None;
        }
        cx.notify();
    }

    /// Asks which rooms the user shares with a person (Matrix user ID),
    /// to show with the direct chat's details.
    pub fn list_mutual_rooms(&mut self, user: String) {
        if let Some(account) = self.active()
            && account.protocol.capabilities().mutual_rooms
        {
            account.send(AccountCommand::ListMutualRooms(user));
        }
    }

    /// Asks for the custom emoji and stickers the open conversation can
    /// use (Matrix).
    pub fn list_image_packs(&mut self) {
        if self.capabilities().image_packs {
            self.send_to_open(MediaCommand::ListImagePacks);
        }
    }

    /// Makes a pack of custom emoji or stickers from pictures: in the open
    /// room (Matrix) or for the account (XMPP).
    pub fn create_pack(&mut self, name: String, pictures: Vec<PathBuf>) {
        self.send_to_open(|conversation| MediaCommand::CreatePack {
            conversation,
            name,
            pictures,
        });
    }

    /// Changes a pack the open conversation can use.
    pub fn change_pack(&mut self, pack: String, change: PackChange) {
        self.send_to_open(|conversation| MediaCommand::ChangePack {
            conversation,
            pack,
            change,
        });
    }

    /// Whether the user can make packs in the open conversation.
    pub fn can_create_packs(&self) -> bool {
        self.active_conversation
            .as_ref()
            .zip(self.active())
            .is_some_and(|(conversation, account)| {
                account.protocol.capabilities().own_stickers
                    || account.makes_packs.contains(conversation)
            })
    }

    /// The id the pack `id` has now: where ids are made of what is in the
    /// pack (XMPP), they change with it.
    pub fn current_pack<'a>(&'a self, id: &'a str) -> &'a str {
        let replaced = self.active().map(|account| &account.replaced_packs);
        let mut now = id;
        while let Some(next) = replaced.and_then(|replaced| replaced.get(now)) {
            now = next;
        }
        now
    }

    /// Adds the pack that a sticker of the open conversation is from to
    /// the account's (XMPP).
    pub fn add_sticker_pack(&mut self, message_id: String, pack: String) {
        let account = self.active_account.clone();
        if let Some(account) = account.and_then(|id| self.account_mut(&id)) {
            account.adding_pack = Some(pack);
        }
        self.send_to_open(|conversation| MediaCommand::AddStickerPack {
            conversation,
            message_id,
        });
    }

    /// The custom emoji and stickers the open conversation can use, once
    /// listed.
    pub fn image_packs(&self) -> &[ImagePack] {
        self.active_conversation
            .as_ref()
            .and_then(|conversation| self.active()?.image_packs.get(conversation))
            .map_or(&[], Vec::as_slice)
    }

    /// Whether the stickers of the open conversation are known yet.
    pub fn image_packs_listed(&self) -> bool {
        self.active_conversation
            .as_ref()
            .zip(self.active())
            .is_some_and(|(conversation, account)| account.image_packs.contains_key(conversation))
    }

    /// Sends a sticker from one of the open conversation's packs, in the
    /// open thread if there is one.
    pub fn send_sticker(&mut self, pack: String, shortcode: String) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| MessageCommand::SendSticker {
            conversation,
            pack,
            shortcode,
            thread,
        });
    }

    /// The rooms the user shares with a person, once listed, besides the
    /// open conversation; `None` until then, or where the server can't
    /// tell.
    pub fn mutual_rooms(&self, user: &str) -> Option<Vec<&Conversation>> {
        let account = self.active()?;
        let rooms = account.mutual_rooms.get(user)?.as_ref()?;
        Some(
            rooms
                .iter()
                .filter(|id| Some(*id) != self.active_conversation.as_ref())
                .filter_map(|id| account.conversations.get(id))
                .collect(),
        )
    }

    pub fn search_users(&mut self, query: String) {
        let query = query.trim().to_owned();
        let Some(account) = self.active_account.clone() else {
            return;
        };
        let Some(account) = self.account_mut(&account) else {
            return;
        };
        if !account.protocol.capabilities().user_directory {
            return;
        }
        if query.chars().count() < 2 {
            account.user_matches = None;
            return;
        }
        if account
            .user_matches
            .as_ref()
            .is_some_and(|(asked, _, _)| asked == &query)
        {
            return;
        }
        account.send(AccountCommand::SearchUsers(query));
    }

    /// The people the user directory found for `query`.
    pub fn user_matches(&self, query: &str) -> &[Member] {
        match self.active().and_then(|a| a.user_matches.as_ref()) {
            Some((asked, users, _)) if asked == query.trim() => users,
            _ => &[],
        }
    }

    /// Opens the public room directory of the account's server, or of
    /// `server`, searching for `query`.
    pub fn browse_directory(
        &mut self,
        server: Option<String>,
        query: String,
        cx: &mut Context<Self>,
    ) {
        self.make_room_for_page(cx);
        self.space_rooms = None;
        let server = server
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let query = query.trim().to_owned();
        self.send_active(RoomCommand::ListPublicRooms {
            server: server.clone(),
            query: query.clone(),
            more: false,
        });
        self.directory = Some(Directory {
            server,
            query,
            rooms: Vec::new(),
            loading: true,
            more: false,
            error: None,
        });
        cx.notify();
    }

    pub fn more_directory(&mut self, cx: &mut Context<Self>) {
        let Some(directory) = self.directory.as_mut() else {
            return;
        };
        directory.loading = true;
        let command = BackendCommand::Room(RoomCommand::ListPublicRooms {
            server: directory.server.clone(),
            query: directory.query.clone(),
            more: true,
        });
        self.send_active(command);
        cx.notify();
    }

    pub fn open_security(&self) -> Option<&ConversationSecurity> {
        self.active()?
            .security
            .get(self.active_conversation.as_ref()?)
    }

    pub fn set_encryption(&mut self, enabled: bool) {
        self.send_to_open(|conversation| EncryptionCommand::SetEncryption {
            conversation,
            enabled,
        });
    }

    pub fn set_key_trust(&mut self, owner: String, device: String, trust: KeyTrust) {
        self.send_to_open(|conversation| EncryptionCommand::SetKeyTrust {
            conversation,
            owner,
            device,
            trust,
        });
    }

    pub fn delete_message(&mut self, message_id: String) {
        self.send_to_open(|conversation| MessageCommand::DeleteMessage {
            conversation,
            message_id,
        });
    }

    /// Tells the open conversation whether the user is typing. Backends
    /// drop repeats.
    pub fn set_typing(&mut self, typing: bool) {
        self.send_to_open(|conversation| ConversationCommand::SetTyping {
            conversation,
            typing,
        });
    }

    /// Marks the open conversation read when a message from someone else
    /// arrived since it was last marked.
    /// The window gained or lost focus. Regaining it marks what arrived in
    /// the open conversation meanwhile as read.
    pub fn set_window_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.window_active == active {
            return;
        }
        self.window_active = active;
        for account in &self.accounts {
            account.send(BackendCommand::SetInForeground(active));
        }
        if let (Some(account), Some(conversation)) = (
            self.active_account.clone(),
            self.active_conversation.clone(),
        ) {
            self.mark_new_messages_read(&account, &conversation);
            if active && self.thread_list.is_none() {
                self.dismiss_notification(&account, &conversation, self.thread_root(), cx);
            }
        }
    }

    fn mark_new_messages_read(&mut self, account: &AccountId, conversation: &ConversationId) {
        if !self.window_active
            || self.thread_list.is_some()
            || self.active_account.as_ref() != Some(account)
            || self.active_conversation.as_ref() != Some(conversation)
        {
            return;
        }
        let Some(account) = self.account(account) else {
            return;
        };
        let Some(last) = self.active_timeline().and_then(|t| t.messages().last()) else {
            return;
        };
        if last.own || self.marked_read.as_ref() == Some(&last.id) {
            return;
        }
        let id = last.id.clone();
        account.send(ConversationCommand::MarkRead(conversation.clone()));
        self.marked_read = Some(id);
    }

    pub fn load_older(&mut self, cx: &mut Context<Self>) {
        let Some(conversation) = self.active_conversation.clone() else {
            return;
        };
        let Some(account_id) = self.active_account.clone() else {
            return;
        };
        if let Some(thread) = &mut self.thread {
            if thread.timeline.at_start || thread.timeline.loading_older {
                return;
            }
            thread.timeline.loading_older = true;
            if let Some(account) = self.account(&account_id) {
                account.send(ThreadCommand::LoadOlderInThread(conversation));
            }
            cx.notify();
            return;
        }
        let Some(account) = self.account_mut(&account_id) else {
            return;
        };
        let timeline = account.timelines.entry(conversation.clone());
        if timeline.at_start || timeline.loading_older {
            return;
        }
        timeline.loading_older = true;
        account.send(ConversationCommand::LoadOlder(conversation));
        cx.notify();
    }

    /// Joins a room, or shows it first where its server can tell about it.
    pub fn look_at(&mut self, target: String, cx: &mut Context<Self>) {
        let previews = self
            .active()
            .is_some_and(|a| a.protocol.capabilities().room_previews);
        if !previews {
            self.join(target);
            return;
        }
        self.send_active(RoomCommand::PreviewRoom(target.clone()));
        self.previewed = Some(PreviewedRoom {
            target,
            result: None,
        });
        cx.notify();
    }

    /// Asks for the settings the open room's server offers.
    pub fn open_room_form(&mut self, cx: &mut Context<Self>) {
        let Some(conversation) = self.active_conversation.clone() else {
            return;
        };
        self.send_active(RoomCommand::FetchSettingsForm(conversation.clone()));
        self.room_form = Some(RoomForm {
            conversation,
            form: None,
            saving: false,
            error: None,
        });
        cx.notify();
    }

    pub fn close_room_form(&mut self, cx: &mut Context<Self>) {
        self.room_form = None;
        cx.notify();
    }

    pub fn close_preview(&mut self, cx: &mut Context<Self>) {
        self.previewed = None;
        cx.notify();
    }

    pub fn join(&mut self, target: String) {
        if let Some(account) = self.active() {
            account.send(RoomCommand::Join(target));
        }
    }

    /// Adds a contact (XMPP) or starts a direct chat (Matrix) on the
    /// active account. The backend reports the conversation ready.
    pub fn add_contact(&mut self, address: String) {
        if let Some(account) = self.active() {
            account.send(AccountCommand::AddContact(address));
        }
    }

    /// Joins or declines the open conversation's invitation.
    pub fn answer_invite(&mut self, accept: bool) {
        let Some(conversation) = self.active_conversation.clone() else {
            return;
        };
        if let Some(account) = self.active() {
            account.send(ConversationCommand::AnswerInvite {
                conversation,
                accept,
            });
        }
    }

    /// Leaves the open group conversation.
    pub fn leave_conversation(&mut self) {
        let Some(conversation) = self.active_conversation.clone() else {
            return;
        };
        if let Some(account) = self.active() {
            account.send(ConversationCommand::LeaveConversation(conversation));
        }
    }

    /// Opens the conversation the backend reported ready, once it is listed
    /// and its account is the active one.
    fn open_ready_conversation(&mut self, cx: &mut Context<Self>) {
        let Some((account_id, conversation, thread)) = self.open_when_listed.clone() else {
            return;
        };
        let account = self.account(&account_id);
        // A space created or joined shows on the rail instead.
        if account.is_some_and(|a| a.spaces.iter().any(|s| s.id == conversation)) {
            self.open_when_listed = None;
            if self.active_account.as_ref() == Some(&account_id) {
                self.browse_space(conversation.clone(), cx);
                self.select_space(Some(conversation), cx);
            }
            return;
        }
        let listed = account.is_some_and(|a| a.conversations.get(&conversation).is_some());
        if !listed {
            return;
        }
        self.open_when_listed = None;
        if self.active_account.as_ref() == Some(&account_id) {
            if self.active_conversation.as_ref() != Some(&conversation) {
                self.open_room(conversation, thread.is_none(), cx);
            }
            if let Some(root) = thread {
                self.open_thread(root, cx);
            } else {
                self.close_thread(cx);
            }
        }
    }

    /// After the user joined conversations they were invited to: their
    /// timelines start over, so history can load, and the open one loads it.
    fn joined_from_invites(&mut self, account_id: &AccountId, invited: Vec<ConversationId>) {
        let active = (self.active_account.as_ref() == Some(account_id))
            .then(|| self.active_conversation.clone())
            .flatten();
        let Some(account) = self.account_mut(account_id) else {
            return;
        };
        for id in invited {
            if account
                .conversations
                .get(&id)
                .is_none_or(|c| c.invite.is_some())
            {
                continue;
            }
            let timeline = account.timelines.entry(id.clone());
            timeline.at_start = false;
            if active.as_ref() == Some(&id) && account.protocol.capabilities().fresh_timelines {
                timeline.loading_older = true;
                account.send(ConversationCommand::LoadOlder(id));
            }
        }
    }

    /// Accepts or declines the open conversation's contact request (XMPP).
    pub fn answer_contact_request(&mut self, accept: bool) {
        let Some(conversation) = self.active_conversation.clone() else {
            return;
        };
        if let Some(account) = self.active() {
            account.send(AccountCommand::AnswerContactRequest {
                conversation,
                accept,
            });
        }
    }

    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        if let Some(account) = self.active() {
            account.send(BackendCommand::Logout);
        }
        cx.notify();
    }

    /// Sends a command to one account and applies `local` to it at once,
    /// so the UI reflects the request before the backend answers.
    fn command(
        &mut self,
        account: &AccountId,
        command: Option<BackendCommand>,
        local: impl FnOnce(&mut Account),
        cx: &mut Context<Self>,
    ) {
        if let Some(account) = self.account_mut(account) {
            if let Some(command) = command {
                account.send(command);
            }
            local(account);
            cx.notify();
        }
    }

    pub fn recover(&mut self, account: &AccountId, key: String, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::Encryption(EncryptionCommand::Recover(key))),
            |a| a.recovery = RecoveryTask::Unlocking,
            cx,
        );
    }

    /// Sets up recovery; `passphrase` unlocks it besides the key.
    pub fn enable_recovery(
        &mut self,
        account: &AccountId,
        passphrase: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.command(
            account,
            Some(BackendCommand::Encryption(
                EncryptionCommand::EnableRecovery { passphrase },
            )),
            |a| a.recovery = RecoveryTask::Enabling,
            cx,
        );
    }

    /// Resets a lost recovery key, or continues the reset with the
    /// password it asked for. `passphrase` is what the user chose to unlock
    /// recovery with at the start.
    pub fn reset_recovery(
        &mut self,
        account: &AccountId,
        password: Option<String>,
        passphrase: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.command(
            account,
            Some(BackendCommand::Encryption(
                EncryptionCommand::ResetRecovery {
                    password,
                    passphrase,
                },
            )),
            |a| a.recovery = RecoveryTask::Resetting,
            cx,
        );
    }

    pub fn login_grant(
        &mut self,
        account: &AccountId,
        action: caelum_core::GrantAction,
        cx: &mut Context<Self>,
    ) {
        self.command(
            account,
            Some(BackendCommand::Encryption(EncryptionCommand::GrantLogin(
                action,
            ))),
            |a| a.recovery = RecoveryTask::Grant(caelum_core::LoginGrant::Waiting),
            cx,
        );
    }

    pub fn clear_recovery(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        let cancel = self
            .account(account)
            .is_some_and(|a| matches!(a.recovery, RecoveryTask::Grant(_)))
            .then_some(BackendCommand::Encryption(EncryptionCommand::GrantLogin(
                caelum_core::GrantAction::Cancel,
            )));
        self.command(account, cancel, |a| a.recovery = RecoveryTask::Idle, cx);
    }

    pub fn start_verification(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::Encryption(
                EncryptionCommand::StartVerification,
            )),
            |a| {
                a.verification = Some(VerificationStage::Waiting);
                a.verification_with = VerificationPeer::OwnDevice;
            },
            cx,
        );
    }

    /// Asks `user_id`, named `name`, to verify each other by comparing
    /// emojis (Matrix).
    pub fn verify_user(&mut self, user_id: String, name: String, cx: &mut Context<Self>) {
        let Some(account) = self.active_account.clone() else {
            return;
        };
        self.command(
            &account,
            Some(BackendCommand::Encryption(EncryptionCommand::VerifyUser(
                user_id,
            ))),
            |a| {
                a.verification = Some(VerificationStage::Waiting);
                a.verification_with = VerificationPeer::User(name);
            },
            cx,
        );
    }

    /// Treats a person whose verified identity changed as unverified.
    pub fn withdraw_verification(&mut self, user_id: String) {
        if let Some(account) = self.active() {
            account.send(EncryptionCommand::WithdrawVerification(user_id));
        }
    }

    /// Accepts that someone the user had not verified changed their
    /// identity.
    pub fn accept_identity(&mut self, user_id: String) {
        if let Some(account) = self.active() {
            account.send(EncryptionCommand::AcceptIdentity(user_id));
        }
    }

    /// People in the open conversation whose identity changed.
    pub fn open_identity_changes(&self) -> &[IdentityChange] {
        self.active()
            .zip(self.active_conversation.as_ref())
            .and_then(|(account, id)| account.identity_changes.get(id))
            .map_or(&[], Vec::as_slice)
    }

    /// Compares emojis instead of letting the other device scan the QR
    /// code.
    /// Hands over the QR code the camera read from the other side of the
    /// verification.
    pub fn scanned_qr(&mut self, account: &AccountId, code: Vec<u8>, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::Encryption(EncryptionCommand::ScannedQr(
                code,
            ))),
            |_| {},
            cx,
        );
    }

    pub fn verify_with_emojis(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::Encryption(
                EncryptionCommand::VerifyWithEmojis,
            )),
            |a| a.verification = Some(VerificationStage::Starting),
            cx,
        );
    }

    pub fn accept_verification(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::Encryption(
                EncryptionCommand::AcceptVerification,
            )),
            |a| a.verification = Some(VerificationStage::Starting),
            cx,
        );
    }

    pub fn confirm_verification(
        &mut self,
        account: &AccountId,
        matches: bool,
        cx: &mut Context<Self>,
    ) {
        self.command(
            account,
            Some(BackendCommand::Encryption(
                EncryptionCommand::ConfirmVerification(matches),
            )),
            |_| {},
            cx,
        );
    }

    /// Closes the verification dialog, cancelling the flow if it is still
    /// running.
    pub fn close_verification(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        let running = self
            .account(account)
            .and_then(|a| a.verification.as_ref())
            .is_some_and(|stage| !stage.is_finished());
        self.command(
            account,
            running.then_some(BackendCommand::Encryption(
                EncryptionCommand::CancelVerification,
            )),
            |a| a.verification = None,
            cx,
        );
    }

    pub fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
    }

    /// Stops all backends but keeps their sessions, for app exit. The future
    /// resolves once every backend has finished stopping.
    pub fn shutdown(&mut self) -> impl Future<Output = ()> + use<> {
        let tasks: Vec<BackendTask> = self
            .accounts
            .iter_mut()
            .filter_map(|account| {
                account.send(BackendCommand::Shutdown);
                account.task.take()
            })
            .collect();
        // The tasks stop concurrently; this only waits for the slowest.
        async move {
            for task in tasks {
                task.finished().await;
            }
        }
    }

    /// Adds an account with no backend and feeds it canned events.
    /// Feeds one canned event to the first account of `protocol`.
    #[cfg(any(test, feature = "demo"))]
    pub fn demo_event(&mut self, protocol: Protocol, event: BackendEvent, cx: &mut Context<Self>) {
        if let Some(id) = self
            .accounts
            .iter()
            .find(|a| a.protocol == protocol)
            .map(|a| a.id.clone())
        {
            self.apply(id, event, cx);
            cx.notify();
        }
    }

    #[cfg(any(test, feature = "demo"))]
    pub fn add_demo_account(
        &mut self,
        protocol: Protocol,
        user_id: &str,
        events: Vec<BackendEvent>,
        cx: &mut Context<Self>,
    ) -> AccountId {
        self.add_offline_account(protocol, user_id, events, cx).0
    }

    /// An account with no backend running: `events` stand in for its
    /// backend, and the commands for it collect in the returned channel.
    #[cfg(any(test, feature = "demo"))]
    pub(crate) fn add_offline_account(
        &mut self,
        protocol: Protocol,
        user_id: &str,
        events: Vec<BackendEvent>,
        cx: &mut Context<Self>,
    ) -> (AccountId, async_channel::Receiver<BackendCommand>) {
        let id = AccountId::generate(protocol);
        let (handle, ctx) = account_channels(
            id.clone(),
            StartMode::Restore,
            self.events.clone(),
            self.storage.clone(),
        );
        self.accounts.push(Account {
            id: id.clone(),
            protocol,
            user_id: user_id.to_owned(),
            connection: Connection::Connecting,
            status: String::new(),
            signing_in: false,
            conversations: ConversationList::default(),
            timelines: Timelines::default(),
            encryption: None,
            grant_ways: Default::default(),
            verification: None,
            verification_with: VerificationPeer::OwnDevice,
            recovery: RecoveryTask::Idle,
            security: HashMap::new(),
            details: HashMap::new(),
            identity_changes: HashMap::new(),
            member_matches: None,
            members: HashMap::new(),
            avatar: None,
            display_name: None,
            avatars: HashMap::new(),
            asked_avatars: Default::default(),
            spaces: Vec::new(),
            devices: None,
            sign_out_needs: None,
            addresses: None,
            linking: Linking::default(),
            ignored: Vec::new(),
            mutual_rooms: HashMap::new(),
            image_packs: HashMap::new(),
            makes_packs: HashSet::new(),
            replaced_packs: HashMap::new(),
            adding_pack: None,
            account_page: None,
            open_page: None,
            password_changed: None,
            delete_failed: None,
            key_file: None,
            presence: None,
            private_receipts: false,
            loads_history: false,
            notify_defaults: None,
            unread_threads: HashSet::new(),
            live_shares: Vec::new(),
            pinned: HashMap::new(),
            user_matches: None,
            handle,
            task: None,
        });
        for event in events {
            self.apply(id.clone(), event, cx);
        }
        if self.active_account.is_none() {
            self.active_account = Some(id.clone());
        }
        cx.notify();
        (id, ctx.commands)
    }

    fn remove_account(&mut self, id: &AccountId, cx: &mut Context<Self>) {
        self.forget_calls(id, cx);
        self.notified.retain(|(account, conversation, thread)| {
            if account == id {
                cx.emit(ChatEvent::DismissNotification(
                    account.clone(),
                    conversation.clone(),
                    thread.clone(),
                ));
            }
            account != id
        });
        self.accounts.retain(|a| &a.id != id);
        self.drafts.remove_account(id);
        if self.display.account_colors.remove(id).is_some() {
            self.save_display();
        }
        self.link_previews
            .retain(|(account, _, _), _| account != id);
        if self.active_account.as_ref() == Some(id) {
            let next = self.signed_in().next().map(|a| a.id.clone());
            self.active_account = next;
            self.active_conversation = None;
            self.space_rooms = None;
            self.directory = None;
            self.before_page = None;
        }
    }
}

/// The link a message shows a preview of: the first in its text, unless it
/// has an attachment or hides some of the text.
pub fn message_link(message: &Message) -> Option<&str> {
    if message.attachment.is_some()
        || message.formatted.as_ref().is_some_and(|r| r.has_spoilers())
        || message.poll.is_some()
        || message.place().is_some()
        || !matches!(message.kind, MessageKind::Text | MessageKind::Notice)
    {
        return None;
    }
    caelum_core::links::first_link(&message.body)
}

#[cfg(test)]
impl ChatState {
    pub(crate) fn apply_test_event(
        &mut self,
        id: AccountId,
        event: BackendEvent,
        cx: &mut Context<Self>,
    ) {
        self.apply(id, event, cx);
        cx.notify();
    }
}
