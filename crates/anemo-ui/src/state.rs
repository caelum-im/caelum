//! Application state: accounts, their conversations and timelines, fed by
//! backend events.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anemo_core::{
    AccountCommand, AccountEvent, AccountHandle, AccountId, AttachmentKind, BackendCommand,
    BackendEvent, BackendTask, Capabilities, Conversation, ConversationCommand,
    ConversationDetails, ConversationId, ConversationList, ConversationSecurity, Device,
    EncryptionCommand, EncryptionEvent, EncryptionStatus, IdentityChange, ImagePack, KeyTrust,
    LinkPreviewResult, LoginRequest, MediaCommand, MediaEvent, Member, Message, MessageCommand,
    MessageKind, MessageState, Notification, NotifyLevel, OwnPresence, Protocol, PushEndpoint,
    ResetAuth, RoomCommand, RoomEvent, Runtime, SignInCode, Space, SpaceChild, StartMode, Storage,
    ThreadCommand, Timeline, TimelineEvent, Timelines, VerificationPeer, VerificationStage,
    account_channels,
};
use async_channel::Sender;
use gpui::{Context, EventEmitter, Task};

use crate::images::Picture;

#[derive(Clone, Debug, PartialEq)]
pub enum Connection {
    Connecting,
    Online,
    Offline(String),
}

/// Progress of a recovery step started from the UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RecoveryTask {
    Grant(anemo_core::LoginGrant),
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
    pub can_grant_login: bool,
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
    /// The spaces the user joined (Matrix).
    pub spaces: Vec<Space>,
    /// The account's sessions, once listed, or why they could not be.
    pub devices: Option<Result<Vec<Device>, String>>,
    /// Signing other sessions out waits for this.
    pub sign_out_needs: Option<ResetAuth>,
    /// The people whose messages the user does not see (Matrix).
    pub ignored: Vec<String>,
    /// The rooms the user shares with people, by their user ID, once
    /// listed; `None` where the server can't tell (Matrix).
    pub mutual_rooms: HashMap<String, Option<Vec<ConversationId>>>,
    /// The custom emoji and stickers each conversation can use, once
    /// listed (Matrix).
    pub image_packs: HashMap<ConversationId, Vec<ImagePack>>,
    /// The availability the user set, once known (Matrix).
    pub presence: Option<OwnPresence>,
    /// Read receipts go only to the user's own devices (Matrix).
    pub private_receipts: bool,
    /// The pinned messages of open rooms (Matrix).
    pub pinned: HashMap<ConversationId, Vec<Message>>,
    /// The last people found in the user directory: for what, who, and any
    /// error.
    pub user_matches: Option<(String, Vec<Member>, Option<String>)>,
    /// How the password and the account are managed, once known:
    /// `Some(url)` on the server's page, `None` in Anemo.
    pub account_page: Option<Option<String>>,
    /// A page of the server to open for the user, once.
    pub open_page: Option<String>,
    /// How the last password change went.
    pub password_changed: Option<Result<(), String>>,
    /// Why the account could not be closed.
    pub delete_failed: Option<String>,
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

    /// Asks for the pictures not asked for yet.
    fn request_avatars<'a>(&mut self, keys: impl IntoIterator<Item = &'a String>) {
        for key in keys {
            if !self.avatars.contains_key(key) {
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
    Favourites,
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
    /// Show a system notification for this conversation, replacing the one
    /// it has.
    Notify(AccountId, Notification),
    /// Remove the conversation's system notification: it was read.
    DismissNotification(AccountId, ConversationId, Option<String>),
    /// The account's pushes are signed with this key (VAPID), or none.
    PushKey(AccountId, Option<String>),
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
}

#[derive(Default)]
pub struct ThreadList {
    pub entries: Vec<anemo_core::ThreadEntry>,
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
    /// The platform scans QR codes (see [`ChatState::with_camera`]).
    can_scan_qr: bool,
    /// Text written and not sent, by conversation and thread.
    drafts: crate::drafts::Drafts,
    /// The space whose rooms the conversation list shows, if one.
    pub space: Option<ConversationId>,
    /// The rooms of a space the user browses, to join them.
    pub space_rooms: Option<SpaceRooms>,
    /// The search of the open conversation, while it shows.
    pub search: Option<Search>,
    /// The public room directory, while the user browses it.
    pub directory: Option<Directory>,
    /// Which conversations the list shows.
    pub list_filter: ListFilter,
    /// What links show, by account, conversation and link.
    link_previews: HashMap<(AccountId, ConversationId, String), LinkPreview>,
    /// Recent emojis and the skin tone, kept on this device.
    emoji_prefs: EmojiPrefs,
    display: DisplayPrefs,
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
}

impl EventEmitter<ChatEvent> for ChatState {}

impl ChatState {
    pub fn new(storage: Storage, cx: &mut Context<Self>) -> Self {
        Self::with_camera(storage, false, cx)
    }

    /// With `can_scan_qr`, the platform scans QR codes, so verifications
    /// offer to scan the other side's code.
    pub fn with_camera(storage: Storage, can_scan_qr: bool, cx: &mut Context<Self>) -> Self {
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
        let emoji_prefs = anemo_core::fs::read(storage.root().join("emoji.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let display: DisplayPrefs = anemo_core::fs::read(storage.root().join("display.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if let Some(factor) = display.zoom {
            crate::zoom::set_factor(factor);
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
            can_scan_qr,
            drafts,
            space: None,
            space_rooms: None,
            search: None,
            directory: None,
            list_filter: ListFilter::All,
            link_previews: HashMap::new(),
            emoji_prefs,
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
        let _ = anemo_core::fs::remove_dir_all(state.staging_dir());
        state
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
        anemo_core::fs::create_dir_all(&dir)?;
        // No spaces: XMPP servers put the name in the upload's URL.
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        Ok(dir.join(format!("voice-message-{stamp}.{extension}")))
    }

    /// A new path to save a file at before the platform moves it to the
    /// user's downloads.
    pub fn staging_path(&self) -> std::io::Result<PathBuf> {
        let dir = self.staging_dir();
        anemo_core::fs::create_dir_all(&dir)?;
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
        let id = AccountId::generate(Protocol::Matrix);
        self.start(
            id,
            Protocol::Matrix,
            String::new(),
            StartMode::QrLogin(code),
        );
        cx.notify();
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
        ctx.can_scan_qr = self.can_scan_qr;
        let task = match protocol {
            Protocol::Matrix => self.runtime.spawn(anemo_matrix::run(ctx)),
            Protocol::Xmpp => self.runtime.spawn(anemo_xmpp::run(ctx)),
        };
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
            can_grant_login: false,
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
            spaces: Vec::new(),
            devices: None,
            sign_out_needs: None,
            ignored: Vec::new(),
            mutual_rooms: HashMap::new(),
            image_packs: HashMap::new(),
            account_page: None,
            open_page: None,
            password_changed: None,
            delete_failed: None,
            presence: None,
            private_receipts: false,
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
        self.thread = Some(OpenThread { root, timeline });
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

    /// The open thread's first message, to send in it.
    fn thread_root(&self) -> Option<String> {
        self.thread.as_ref().map(|t| t.root.clone())
    }

    pub fn select_account(&mut self, id: AccountId, cx: &mut Context<Self>) {
        if self.active_account.as_ref() != Some(&id) {
            self.close_conversation(cx);
            self.active_account = Some(id);
            self.space = None;
            self.space_rooms = None;
            self.directory = None;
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
                    ListFilter::Favourites => c.favourite,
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

    /// Lists the rooms of `space`, joined or not.
    pub fn browse_space(&mut self, space: ConversationId, cx: &mut Context<Self>) {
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
        });
        cx.notify();
    }

    /// Loads more of the rooms of the space being browsed.
    pub fn more_space_rooms(&mut self, cx: &mut Context<Self>) {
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

    pub fn close_space_rooms(&mut self, cx: &mut Context<Self>) {
        self.space_rooms = None;
        cx.notify();
    }

    /// Shows the search of the open conversation.
    pub fn open_search(&mut self, cx: &mut Context<Self>) {
        if self.active_conversation.is_some() && self.search.is_none() {
            self.search = Some(Search::default());
            cx.notify();
        }
    }

    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        self.search = None;
        cx.notify();
    }

    /// Searches the open conversation for `query`.
    pub fn search(&mut self, query: String, cx: &mut Context<Self>) {
        let query = query.trim().to_owned();
        let search = self.search.get_or_insert_with(Search::default);
        search.messages.clear();
        search.note = None;
        search.error = None;
        search.loading = !query.is_empty();
        search.query = query.clone();
        if !query.is_empty() {
            self.send_to_open(|conversation| ConversationCommand::Search {
                conversation,
                query,
            });
        }
        cx.notify();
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
        if in_front {
            return;
        }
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
            .and_then(|bytes| anemo_core::fs::write(&path, bytes))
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
                if let Err(e) = anemo_core::fs::write(&path, bytes) {
                    log::warn!("could not save {}: {e}", path.display());
                }
            }
            Err(e) => log::warn!("could not encode the emoji choices: {e}"),
        }
    }

    pub fn send_file(&mut self, path: PathBuf) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| MessageCommand::SendFile {
            conversation,
            path,
            thread,
        });
    }

    pub fn send_voice(&mut self, path: PathBuf, duration_ms: u64, waveform: Vec<u16>) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| MessageCommand::SendVoice {
            conversation,
            path,
            duration_ms,
            waveform,
            thread,
        });
    }

    pub fn save_media(&mut self, message_id: String, path: PathBuf) {
        self.saving.insert(path.clone(), message_id.clone());
        self.send_to_open(|conversation| MediaCommand::SaveMedia {
            conversation,
            message_id,
            path,
        });
    }

    /// Shows `image` for every image preview waiting in the open
    /// conversation, as if the backend had sent it.
    #[cfg(feature = "demo")]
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
    /// none yet, and of its videos where they come with one (Matrix).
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
        let wanted: Vec<String> = timeline
            .messages()
            .iter()
            .filter(|m| {
                m.attachment.as_ref().is_some_and(|a| {
                    a.kind == AttachmentKind::Image || (videos && a.kind == AttachmentKind::Video)
                }) && matches!(
                    m.state,
                    MessageState::Sent | MessageState::Delivered | MessageState::Read
                ) && !self.previews.contains_key(&m.id)
            })
            .map(|m| m.id.clone())
            .collect();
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
    pub fn create_room(&mut self, name: String, private: bool, invite: Vec<String>) {
        if let Some(account) = self.active() {
            account.send(RoomCommand::CreateRoom {
                name,
                private,
                invite,
            });
        }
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

    /// The page the backend asked to open for the account, once.
    pub fn take_open_page(&mut self, account: &AccountId) -> Option<String> {
        self.account_mut(account)?.open_page.take()
    }

    /// Forgets how the last password change and account deletion went.
    pub fn clear_account_results(&mut self, account: &AccountId) {
        if let Some(account) = self.account_mut(account) {
            account.password_changed = None;
            account.delete_failed = None;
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

    /// The custom emoji and stickers the open conversation can use, once
    /// listed.
    pub fn image_packs(&self) -> &[ImagePack] {
        self.active_conversation
            .as_ref()
            .and_then(|conversation| self.active()?.image_packs.get(conversation))
            .map_or(&[], Vec::as_slice)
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

    pub fn close_directory(&mut self, cx: &mut Context<Self>) {
        self.directory = None;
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
        let listed = self
            .account(&account_id)
            .is_some_and(|a| a.conversations.get(&conversation).is_some());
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

    pub fn enable_recovery(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::Encryption(
                EncryptionCommand::EnableRecovery,
            )),
            |a| a.recovery = RecoveryTask::Enabling,
            cx,
        );
    }

    /// Resets a lost recovery key, or continues the reset with the
    /// password it asked for.
    pub fn reset_recovery(
        &mut self,
        account: &AccountId,
        password: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.command(
            account,
            Some(BackendCommand::Encryption(
                EncryptionCommand::ResetRecovery { password },
            )),
            |a| a.recovery = RecoveryTask::Resetting,
            cx,
        );
    }

    pub fn login_grant(
        &mut self,
        account: &AccountId,
        action: anemo_core::GrantAction,
        cx: &mut Context<Self>,
    ) {
        self.command(
            account,
            Some(BackendCommand::Encryption(EncryptionCommand::GrantLogin(
                action,
            ))),
            |a| a.recovery = RecoveryTask::Grant(anemo_core::LoginGrant::Waiting),
            cx,
        );
    }

    pub fn clear_recovery(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        let cancel = self
            .account(account)
            .is_some_and(|a| matches!(a.recovery, RecoveryTask::Grant(_)))
            .then_some(BackendCommand::Encryption(EncryptionCommand::GrantLogin(
                anemo_core::GrantAction::Cancel,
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
    #[cfg(feature = "demo")]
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
            can_grant_login: false,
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
            spaces: Vec::new(),
            devices: None,
            sign_out_needs: None,
            ignored: Vec::new(),
            mutual_rooms: HashMap::new(),
            image_packs: HashMap::new(),
            account_page: None,
            open_page: None,
            password_changed: None,
            delete_failed: None,
            presence: None,
            private_receipts: false,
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
        }
    }

    fn apply(&mut self, id: AccountId, event: BackendEvent, cx: &mut Context<Self>) {
        let active_conversation = self.active_conversation.clone();
        let is_active = self.active_account.as_ref() == Some(&id);
        let Some(account) = self.account_mut(&id) else {
            return;
        };
        match event {
            BackendEvent::Encryption(EncryptionEvent::CanGrantLogin) => {
                account.can_grant_login = true
            }
            BackendEvent::Encryption(EncryptionEvent::LoginGrant(stage)) => {
                if matches!(account.recovery, RecoveryTask::Grant(_)) {
                    account.recovery = RecoveryTask::Grant(stage);
                }
            }
            BackendEvent::Status(status) => {
                // An empty status means connected and up to date.
                if status.is_empty() && matches!(account.connection, Connection::Offline(_)) {
                    account.connection = Connection::Online;
                }
                account.status = status;
            }
            BackendEvent::LoggedIn { user_id } => {
                account.user_id = user_id;
                account.connection = Connection::Online;
                if account.signing_in {
                    account.signing_in = false;
                    self.close_conversation(cx);
                    self.active_account = Some(id.clone());
                    cx.emit(ChatEvent::LoginSucceeded(id));
                }
            }
            BackendEvent::LoginFailed(reason) => {
                if account.signing_in {
                    self.remove_account(&id, cx);
                    cx.emit(ChatEvent::LoginFailed(reason));
                } else {
                    account.connection = Connection::Offline(reason.clone());
                    self.error = Some(format!("{}: {reason}", account.user_id));
                }
            }
            BackendEvent::ContinueInBrowser(url) => {
                if account.signing_in {
                    cx.emit(ChatEvent::ContinueInBrowser(url));
                }
            }
            BackendEvent::SignInCode(code) => {
                if account.signing_in {
                    cx.emit(ChatEvent::SignInCode(code));
                }
            }
            BackendEvent::Disconnected(reason) => account.connection = Connection::Offline(reason),
            BackendEvent::Room(RoomEvent::ConversationsReset(list)) => {
                account.connection = Connection::Online;
                let invited = invited(account);
                let read = read_since(account, &list);
                account.request_avatars(list.iter().filter_map(|c| c.avatar.as_ref()));
                account.conversations.reset(list);
                for (conversation, thread) in read {
                    self.dismiss_notification(&id, &conversation, thread, cx);
                }
                self.joined_from_invites(&id, invited);
                self.open_ready_conversation(cx);
            }
            BackendEvent::Room(RoomEvent::ConversationReady(conversation)) => {
                self.open_when_listed = Some((id.clone(), conversation, None));
                self.open_ready_conversation(cx);
            }
            BackendEvent::Room(RoomEvent::ConversationUpserted(mut conversation)) => {
                if is_active && active_conversation.as_ref() == Some(&conversation.id) {
                    conversation.unread = conversation.thread_unread.values().sum();
                }
                let invited = invited(account);
                let read = read_since(account, std::slice::from_ref(&conversation));
                account.request_avatars(conversation.avatar.as_ref());
                account.conversations.upsert(conversation);
                for (conversation, thread) in read {
                    self.dismiss_notification(&id, &conversation, thread, cx);
                }
                self.joined_from_invites(&id, invited);
                self.open_ready_conversation(cx);
            }
            BackendEvent::Room(RoomEvent::ConversationRemoved(conversation)) => {
                account.conversations.remove(&conversation);
                if is_active && active_conversation.as_ref() == Some(&conversation) {
                    self.active_conversation = None;
                }
            }
            BackendEvent::Timeline(TimelineEvent::TimelineReset {
                conversation,
                messages,
            }) => {
                account.request_pictures(&messages);
                account
                    .timelines
                    .entry(conversation.clone())
                    .reset(messages);
                self.mark_new_messages_read(&id, &conversation);
                self.request_previews(&id, &conversation);
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                conversation,
                messages,
            }) => {
                account.request_pictures(&messages);
                account
                    .timelines
                    .entry(conversation.clone())
                    .upsert(messages);
                self.mark_new_messages_read(&id, &conversation);
                self.request_previews(&id, &conversation);
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            BackendEvent::Media(MediaEvent::Media {
                conversation,
                message_id,
                whole,
                result,
                ..
            }) => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if open {
                    self.downloads.remove(&message_id);
                }
                if open && self.previews.contains_key(&message_id) {
                    let preview = match result.map(Preview::decode) {
                        Ok(Preview::Ready { image, size, .. }) => {
                            Preview::Ready { image, size, whole }
                        }
                        Ok(preview) => preview,
                        Err(reason) => Preview::Failed(reason),
                    };
                    self.previews.insert(message_id.clone(), preview);
                    cx.emit(ChatEvent::PreviewChanged(id, conversation, message_id));
                }
            }
            BackendEvent::Media(MediaEvent::DownloadProgress {
                conversation,
                message_id,
                received,
                total,
            }) => {
                if is_active && active_conversation.as_ref() == Some(&conversation) {
                    self.downloads.insert(message_id, (received, total));
                }
            }
            BackendEvent::Timeline(TimelineEvent::Receipt {
                conversation,
                message_id,
                state,
            }) => {
                let timeline = account.timelines.entry(conversation.clone());
                if timeline.apply_receipt(&message_id, state) {
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            BackendEvent::Timeline(TimelineEvent::Typing {
                conversation,
                users,
            }) => account.timelines.entry(conversation).typing = users,
            BackendEvent::Timeline(TimelineEvent::ThreadList {
                conversation,
                entries,
                more,
                error,
            }) => {
                if is_active
                    && active_conversation.as_ref() == Some(&conversation)
                    && self.thread_list.is_some()
                {
                    self.thread_list = Some(ThreadList {
                        entries,
                        loading: false,
                        more,
                        error,
                    });
                }
            }
            BackendEvent::Timeline(TimelineEvent::ThreadReset {
                conversation,
                root,
                messages,
            }) => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                account.request_pictures(&messages);
                if let Some(thread) = self.thread.as_mut().filter(|t| open && t.root == root) {
                    thread.timeline.reset(messages);
                    self.mark_new_messages_read(&id, &conversation);
                    self.request_previews(&id, &conversation);
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            BackendEvent::Timeline(TimelineEvent::HistoryPageFinished {
                conversation,
                thread,
                error,
            }) => {
                let timeline = match thread {
                    Some(root) => self
                        .thread
                        .as_mut()
                        .filter(|t| {
                            is_active
                                && active_conversation.as_ref() == Some(&conversation)
                                && t.root == root
                        })
                        .map(|t| &mut t.timeline),
                    None => Some(account.timelines.entry(conversation.clone())),
                };
                if let Some(timeline) = timeline {
                    timeline.loading_older = false;
                    if let Some(error) = error {
                        self.error = Some(error);
                    }
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            BackendEvent::Timeline(TimelineEvent::ThreadExhausted { conversation, root }) => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if let Some(thread) = self.thread.as_mut().filter(|t| open && t.root == root) {
                    thread.timeline.at_start = true;
                    thread.timeline.loading_older = false;
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            BackendEvent::Timeline(TimelineEvent::HistoryExhausted(conversation)) => {
                let timeline = account.timelines.entry(conversation.clone());
                timeline.at_start = true;
                timeline.loading_older = false;
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            BackendEvent::Error(message) => {
                // A failed verification start leaves its dialog waiting.
                if account.verification == Some(VerificationStage::Waiting) {
                    account.verification = None;
                }
                self.error = Some(message);
            }
            BackendEvent::Encryption(EncryptionEvent::Encryption(status)) => {
                account.encryption = Some(status)
            }
            BackendEvent::Room(RoomEvent::Details(details)) => {
                account
                    .details
                    .insert(details.conversation.clone(), details);
            }
            BackendEvent::Encryption(EncryptionEvent::Security(security)) => {
                account
                    .security
                    .insert(security.conversation.clone(), security);
            }
            BackendEvent::Encryption(EncryptionEvent::VerificationWith(peer)) => {
                account.verification_with = peer
            }
            BackendEvent::Encryption(EncryptionEvent::Verification(stage)) => {
                // The end of a flow the user already closed needs no dialog.
                if !(stage.is_finished() && account.verification.is_none()) {
                    account.verification = Some(stage);
                }
            }
            BackendEvent::Encryption(EncryptionEvent::RecoveryKey(key)) => {
                account.recovery = RecoveryTask::NewKey(key)
            }
            BackendEvent::Encryption(EncryptionEvent::RecoveryUnlocked) => {
                account.recovery = RecoveryTask::Unlocked
            }
            BackendEvent::Encryption(EncryptionEvent::RecoveryFailed(reason)) => {
                account.recovery = RecoveryTask::Failed(reason)
            }
            BackendEvent::Encryption(EncryptionEvent::ResetNeeds(ResetAuth::Password {
                retry,
            })) => account.recovery = RecoveryTask::ResetPassword { retry },
            BackendEvent::Encryption(EncryptionEvent::ResetNeeds(ResetAuth::Approve(url))) => {
                account.recovery = RecoveryTask::ResetApproval(url)
            }
            BackendEvent::Encryption(EncryptionEvent::IdentityChanges {
                conversation,
                changes,
            }) => {
                if changes.is_empty() {
                    account.identity_changes.remove(&conversation);
                } else {
                    account.identity_changes.insert(conversation, changes);
                }
            }
            BackendEvent::Media(MediaEvent::Saved(path)) => {
                self.save_ended(&path);
                cx.emit(ChatEvent::Saved(path));
            }
            BackendEvent::Media(MediaEvent::SaveFailed { path, error }) => {
                self.save_ended(&path);
                self.error = Some(error);
                cx.emit(ChatEvent::SaveFailed(path));
            }
            BackendEvent::Room(RoomEvent::MemberMatches {
                conversation,
                query,
                members,
            }) => account.member_matches = Some((conversation, query, members)),
            BackendEvent::Room(RoomEvent::Members {
                conversation,
                members,
            }) => {
                account.request_avatars(members.iter().filter_map(|m| m.avatar.as_ref()));
                account.members.insert(conversation, members);
            }
            BackendEvent::LoggedOut => self.remove_account(&id, cx),
            BackendEvent::Media(MediaEvent::Avatar { key, result }) => {
                let avatar = match result.map(Preview::decode) {
                    Ok(Preview::Ready { image, .. }) => Avatar::Ready(image),
                    _ => Avatar::Failed,
                };
                account.avatars.insert(key, avatar);
            }
            BackendEvent::Account(AccountEvent::OwnAvatar(key)) => {
                account.request_avatars(key.as_ref());
                account.avatar = key;
            }
            BackendEvent::Account(AccountEvent::OwnName(name)) => {
                account.display_name = name.filter(|n| !n.trim().is_empty());
            }
            BackendEvent::Room(RoomEvent::Spaces(spaces)) => {
                account.request_avatars(spaces.iter().filter_map(|s| s.avatar.as_ref()));
                account.spaces = spaces;
                if is_active
                    && let Some(space) = &self.space
                    && !self
                        .active()
                        .is_some_and(|a| a.spaces.iter().any(|s| &s.id == space))
                {
                    self.space = None;
                }
            }
            BackendEvent::Room(RoomEvent::SpaceRooms {
                space,
                rooms,
                more,
                error,
            }) => {
                account.request_avatars(rooms.iter().filter_map(|r| r.avatar.as_ref()));
                if let Some(listing) = self
                    .space_rooms
                    .as_mut()
                    .filter(|l| is_active && l.space == space)
                {
                    listing.rooms = rooms;
                    listing.more = more;
                    listing.error = error;
                    listing.loading = false;
                }
            }
            BackendEvent::Timeline(TimelineEvent::SearchResults {
                conversation,
                query,
                messages,
                note,
                error,
            }) => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if let Some(search) = self.search.as_mut().filter(|s| open && s.query == query) {
                    search.messages = messages;
                    search.note = note;
                    search.error = error;
                    search.loading = false;
                }
            }
            BackendEvent::Media(MediaEvent::LinkPreview {
                conversation,
                url,
                result,
            }) => {
                let preview = match result {
                    LinkPreviewResult::Ready(page) => LinkPreview::Ready {
                        url: page.url,
                        title: page.title,
                        description: page.description,
                        site: page.site,
                        image: page.image.and_then(|bytes| match Preview::decode(bytes) {
                            Preview::Ready { image, .. } => Some(image),
                            _ => None,
                        }),
                    },
                    LinkPreviewResult::AskFirst => LinkPreview::AskFirst,
                    LinkPreviewResult::Nothing => LinkPreview::None,
                    LinkPreviewResult::Failed(reason) => {
                        log::debug!("link preview of {url}: {reason}");
                        LinkPreview::None
                    }
                };
                self.link_previews
                    .insert((id.clone(), conversation.clone(), url.clone()), preview);
                cx.emit(ChatEvent::LinkPreviewChanged(id, conversation, url));
            }
            BackendEvent::Notify(notification) => self.notify(id, notification, cx),
            BackendEvent::Account(AccountEvent::PushKey(key)) => {
                cx.emit(ChatEvent::PushKey(id, key))
            }
            BackendEvent::Room(RoomEvent::Pinned {
                conversation,
                messages,
            }) => {
                account.pinned.insert(conversation, messages);
            }
            BackendEvent::Room(RoomEvent::PublicRooms {
                server,
                query,
                rooms,
                more,
                error,
            }) => {
                account.request_avatars(rooms.iter().filter_map(|r| r.avatar.as_ref()));
                if let Some(directory) = self
                    .directory
                    .as_mut()
                    .filter(|d| is_active && d.server == server && d.query == query)
                {
                    directory.rooms = rooms;
                    directory.more = more;
                    directory.error = error;
                    directory.loading = false;
                }
            }
            BackendEvent::Account(AccountEvent::UserMatches {
                query,
                users,
                error,
            }) => {
                account.request_avatars(users.iter().filter_map(|u| u.avatar.as_ref()));
                account.user_matches = Some((query, users, error));
            }
            BackendEvent::Account(AccountEvent::Devices(devices)) => {
                account.devices = Some(devices);
                account.sign_out_needs = None;
            }
            BackendEvent::Account(AccountEvent::SignOutNeeds(auth)) => {
                account.sign_out_needs = Some(auth)
            }
            BackendEvent::Account(AccountEvent::IgnoredUsers(users)) => account.ignored = users,
            BackendEvent::Account(AccountEvent::MutualRooms { user, rooms }) => {
                account.mutual_rooms.insert(user, rooms);
            }
            BackendEvent::Media(MediaEvent::ImagePacks {
                conversation,
                packs,
            }) => {
                account.request_images(packs.iter().flat_map(|pack| {
                    pack.avatar
                        .iter()
                        .chain(pack.images.iter().map(|image| &image.key))
                }));
                account.image_packs.insert(conversation, packs);
            }
            BackendEvent::Account(AccountEvent::OwnPresence(presence)) => {
                account.presence = Some(presence)
            }
            BackendEvent::Account(AccountEvent::PrivateReceipts(private)) => {
                account.private_receipts = private
            }
            BackendEvent::Done(text) => self.set_notice(text, cx),
            BackendEvent::Account(AccountEvent::AccountPage(page)) => {
                account.account_page = Some(page)
            }
            BackendEvent::Account(AccountEvent::OpenPage(url)) => account.open_page = Some(url),
            BackendEvent::Account(AccountEvent::PasswordChanged(result)) => {
                account.password_changed = Some(result)
            }
            BackendEvent::Account(AccountEvent::DeleteFailed(reason)) => {
                account.delete_failed = Some(reason)
            }
        }
    }
}

/// The link a message shows a preview of: the first in its text, unless it
/// has an attachment.
pub fn message_link(message: &Message) -> Option<&str> {
    if message.attachment.is_some()
        || message.poll.is_some()
        || !matches!(message.kind, MessageKind::Text | MessageKind::Notice)
    {
        return None;
    }
    anemo_core::links::first_link(&message.body)
}

/// Reading one thread elsewhere can leave the rest of its room unread.
fn read_since(
    account: &Account,
    updated: &[anemo_core::Conversation],
) -> Vec<(ConversationId, Option<String>)> {
    let mut read = Vec::new();
    for c in updated {
        let Some(old) = account.conversations.get(&c.id) else {
            continue;
        };
        for thread in crate::read_between(old, c) {
            read.push((c.id.clone(), thread));
        }
    }
    read
}

fn invited(account: &Account) -> Vec<ConversationId> {
    account
        .conversations
        .items()
        .iter()
        .filter(|c| c.invite.is_some())
        .map(|c| c.id.clone())
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    use anemo_core::{DeviceTrust, EncryptionStatus, RecoveryStatus};
    use gpui::{AppContext as _, TestAppContext};

    #[gpui::test]
    fn display_preferences_survive_restart_and_forget_removed_accounts(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let open = |cx: &mut TestAppContext| {
            let storage = Storage::new(dir.path(), false).unwrap();
            cx.new(|cx| ChatState::new(storage, cx))
        };
        let id = AccountId("local".into());
        open(cx).update(cx, |chat, cx| {
            assert!(!chat.compact());
            chat.toggle_compact(cx);
            chat.set_account_color(id.clone(), Some(0x3963bb), cx);
        });
        open(cx).update(cx, |chat, cx| {
            assert!(chat.compact());
            assert_eq!(chat.account_color(&id), Some(0x3963bb));
            chat.remove_account(&id, cx);
        });
        open(cx).read_with(cx, |chat, _| {
            assert!(chat.compact());
            assert_eq!(chat.account_color(&id), None);
        });
    }

    fn stage(chat: &ChatState, id: &AccountId) -> Option<VerificationStage> {
        chat.account(id).unwrap().verification.clone()
    }

    #[gpui::test]
    fn verification_dialog_follows_backend_and_user(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let id = chat.add_demo_account(Protocol::Matrix, "@me:example.org", vec![], cx);
            assert_eq!(chat.account(&id).unwrap().encryption, None);
            let status = EncryptionStatus {
                device: DeviceTrust::Unverified,
                recovery: RecoveryStatus::Incomplete,
            };
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::Encryption(status)),
                cx,
            );
            assert_eq!(chat.account(&id).unwrap().encryption, Some(status));

            let incoming = VerificationStage::Incoming {
                device: "Phone".into(),
            };
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::Verification(incoming.clone())),
                cx,
            );
            assert_eq!(stage(chat, &id), Some(incoming.clone()));

            // Declining closes the dialog, and the cancellation the backend
            // then reports does not reopen it.
            chat.close_verification(&id, cx);
            assert_eq!(stage(chat, &id), None);
            let cancelled = VerificationStage::Cancelled("Verification cancelled.".into());
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::Verification(cancelled.clone())),
                cx,
            );
            assert_eq!(stage(chat, &id), None);

            // A cancellation from the other side while the dialog is open shows.
            chat.start_verification(&id, cx);
            assert_eq!(stage(chat, &id), Some(VerificationStage::Waiting));
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::Verification(cancelled.clone())),
                cx,
            );
            assert_eq!(stage(chat, &id), Some(cancelled));
            chat.close_verification(&id, cx);

            // A failed start closes the waiting dialog and shows the error.
            chat.start_verification(&id, cx);
            chat.apply(id.clone(), BackendEvent::Error("no identity".into()), cx);
            assert_eq!(stage(chat, &id), None);
            assert_eq!(chat.error.as_deref(), Some("no identity"));

            // Verifying a person names them in the dialog; verifying this
            // device again names no one.
            chat.verify_user("@bob:example.org".into(), "Bob".into(), cx);
            let account = chat.account(&id).unwrap();
            assert_eq!(account.verification, Some(VerificationStage::Waiting));
            assert_eq!(
                account.verification_with,
                VerificationPeer::User("Bob".into())
            );
            chat.close_verification(&id, cx);
            chat.start_verification(&id, cx);
            assert_eq!(
                chat.account(&id).unwrap().verification_with,
                VerificationPeer::OwnDevice
            );
            chat.close_verification(&id, cx);

            // A person's request says who they are before it shows.
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::VerificationWith(
                    VerificationPeer::User("Carol".into()),
                )),
                cx,
            );
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::Verification(incoming.clone())),
                cx,
            );
            let account = chat.account(&id).unwrap();
            assert_eq!(account.verification, Some(incoming));
            assert_eq!(
                account.verification_with,
                VerificationPeer::User("Carol".into())
            );
        });
    }

    #[gpui::test]
    fn messages_count_as_read_only_while_the_window_has_focus(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let juliet = ConversationId("juliet@example.net".into());
            let list = vec![anemo_core::Conversation::new(
                juliet.0.clone(),
                "Juliet",
                anemo_core::ConversationKind::Direct,
            )];
            let (id, commands) = chat.add_offline_account(
                Protocol::Xmpp,
                "me@example.net",
                vec![BackendEvent::Room(RoomEvent::ConversationsReset(list))],
                cx,
            );
            let marks = || {
                std::iter::from_fn(|| commands.try_recv().ok())
                    .filter(|c| {
                        matches!(
                            c,
                            BackendCommand::Conversation(ConversationCommand::MarkRead(_))
                        )
                    })
                    .count()
            };
            let message = |chat: &mut ChatState, n: u32, own: bool, cx: &mut Context<ChatState>| {
                let sender = if own {
                    "me@example.net"
                } else {
                    "juliet@example.net"
                };
                let mut m = anemo_core::Message::text(format!("m{n}"), sender, "hi", n.into());
                m.own = own;
                chat.apply(
                    id.clone(),
                    BackendEvent::Timeline(TimelineEvent::MessagesUpserted {
                        conversation: juliet.clone(),
                        messages: vec![m],
                    }),
                    cx,
                );
            };

            // In the background, opening a chat and receiving messages
            // marks nothing read.
            chat.set_window_active(false, cx);
            chat.open_conversation(juliet.clone(), cx);
            message(chat, 1, false, cx);
            assert_eq!(marks(), 0);

            // Focus marks what arrived meanwhile, and later messages too.
            chat.set_window_active(true, cx);
            assert_eq!(marks(), 1);
            message(chat, 2, false, cx);
            assert_eq!(marks(), 1);
            // Own messages need no marking, and regaining focus with nothing
            // new marks nothing.
            message(chat, 3, true, cx);
            chat.set_window_active(false, cx);
            chat.set_window_active(true, cx);
            assert_eq!(marks(), 0);
        });
    }

    #[gpui::test]
    fn notifications_show_for_chats_out_of_sight_and_go_once_read(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        let seen = Rc::new(RefCell::new(Vec::<String>::new()));
        let record = seen.clone();
        cx.update(|cx| {
            cx.subscribe(&chat, move |_, event: &ChatEvent, _| match event {
                ChatEvent::Notify(_, n) => record
                    .borrow_mut()
                    .push(format!("show {}", n.conversation.0)),
                ChatEvent::DismissNotification(_, c, _) => {
                    record.borrow_mut().push(format!("dismiss {}", c.0))
                }
                _ => {}
            })
            .detach()
        });
        let take = || std::mem::take(&mut *seen.borrow_mut());
        let juliet = ConversationId("juliet@example.net".into());
        let romeo = ConversationId("romeo@example.net".into());
        let (id, _commands) = chat.update(cx, |chat, cx| {
            chat.add_offline_account(
                Protocol::Xmpp,
                "me@example.net",
                vec![listed(&juliet.0), listed(&romeo.0)],
                cx,
            )
        });
        let notify = |cx: &mut TestAppContext, conversation: &ConversationId| {
            let n = Notification::new(conversation.clone(), "Someone", None, "hi", false);
            chat.update(cx, |chat, cx| {
                chat.apply(id.clone(), BackendEvent::Notify(n), cx)
            });
        };
        let unread = |cx: &mut TestAppContext, conversation: &ConversationId, count: u64| {
            let mut c = anemo_core::Conversation::new(
                conversation.0.clone(),
                conversation.0.clone(),
                anemo_core::ConversationKind::Direct,
            );
            c.unread = count;
            chat.update(cx, |chat, cx| {
                chat.apply(
                    id.clone(),
                    BackendEvent::Room(RoomEvent::ConversationUpserted(c)),
                    cx,
                )
            });
        };

        // With Juliet open in front, only Romeo's message notifies.
        chat.update(cx, |chat, cx| {
            chat.set_window_active(true, cx);
            chat.open_conversation(juliet.clone(), cx);
        });
        notify(cx, &juliet);
        notify(cx, &romeo);
        assert_eq!(take(), ["show romeo@example.net"]);

        // In the background Juliet's notifies too, and focus on her chat
        // removes it.
        chat.update(cx, |chat, cx| chat.set_window_active(false, cx));
        notify(cx, &juliet);
        assert_eq!(take(), ["show juliet@example.net"]);
        chat.update(cx, |chat, cx| chat.set_window_active(true, cx));
        assert_eq!(take(), ["dismiss juliet@example.net"]);

        // Reading Romeo's chat elsewhere removes his, once.
        unread(cx, &romeo, 2);
        unread(cx, &romeo, 0);
        unread(cx, &romeo, 0);
        assert_eq!(take(), ["dismiss romeo@example.net"]);

        // Opening a notified chat with focus removes its notification.
        notify(cx, &romeo);
        chat.update(cx, |chat, cx| {
            chat.notification_opened(id.clone(), romeo.clone(), None, cx)
        });
        assert_eq!(
            take(),
            ["show romeo@example.net", "dismiss romeo@example.net"]
        );

        // Signing out removes what the account had showing.
        notify(cx, &juliet);
        chat.update(cx, |chat, cx| {
            chat.apply(id.clone(), BackendEvent::LoggedOut, cx)
        });
        assert_eq!(
            take(),
            ["show juliet@example.net", "dismiss juliet@example.net"]
        );
        chat.update(cx, |chat, _| assert!(chat.take_notified().is_empty()));
    }
    fn listed(jid: &str) -> BackendEvent {
        BackendEvent::Room(RoomEvent::ConversationUpserted(
            anemo_core::Conversation::new(jid, jid, anemo_core::ConversationKind::Direct),
        ))
    }

    #[gpui::test]
    fn thread_notifications_survive_startup_and_follow_the_visible_timeline(
        cx: &mut TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let (id, commands) =
                chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![], cx);
            let room = ConversationId("!room:example.org".into());
            let root = "$old".to_owned();
            chat.set_window_active(true, cx);
            chat.notification_opened(id.clone(), room.clone(), Some(root.clone()), cx);
            assert!(chat.thread.is_none());
            chat.apply(id.clone(), listed(&room.0), cx);
            assert_eq!(chat.thread_root(), Some(root.clone()));
            assert!(std::iter::from_fn(|| commands.try_recv().ok()).any(|cmd| {
                assert!(!matches!(cmd, BackendCommand::Conversation(ConversationCommand::MarkRead(_))));
                matches!(cmd, BackendCommand::Thread(ThreadCommand::OpenThread { root: r, .. }) if r == root)
            }));
            let mut reply = Notification::new(room.clone(), "Room", None, "reply", false);
            reply.thread = Some(root.clone());
            chat.notify(id.clone(), reply.clone(), cx);
            assert!(chat.notified.is_empty());
            chat.notification_opened(id.clone(), room.clone(), None, cx);
            assert!(chat.thread.is_none());
            chat.notify(id.clone(), reply, cx);
            assert_eq!(chat.notified.len(), 1);
            chat.open_thread(root, cx);
            assert!(chat.notified.is_empty());
        });
    }

    #[gpui::test]
    fn notification_buttons_answer_without_opening_the_chat(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let (id, commands) =
                chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![], cx);
            let room = ConversationId("!room:example.org".into());
            let root = "$root".to_owned();
            let mut message = Notification::new(room.clone(), "Room", None, "hi", false);
            message.thread = Some(root.clone());
            chat.notify(id.clone(), message.clone(), cx);
            while commands.try_recv().is_ok() {}

            chat.notification_mark_read(id.clone(), room.clone(), Some(root.clone()), cx);
            assert!(chat.notified.is_empty());
            assert!(chat.active_conversation.is_none());
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Conversation(ConversationCommand::MarkNotificationRead { conversation, thread }))
                    if conversation == room && thread.as_ref() == Some(&root)
            ));

            // A blank reply sends nothing; a reply goes to the thread.
            chat.notify(id.clone(), message, cx);
            chat.notification_reply(id.clone(), room.clone(), Some(root.clone()), " ".into(), cx);
            assert!(commands.try_recv().is_err());
            assert_eq!(chat.notified.len(), 1);
            chat.notification_reply(
                id.clone(),
                room.clone(),
                Some(root.clone()),
                " On my way \n".into(),
                cx,
            );
            assert!(chat.notified.is_empty());
            assert!(chat.active_conversation.is_none());
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Conversation(ConversationCommand::ReplyToNotification { conversation, thread, body }))
                    if conversation == room && thread == Some(root) && body == "On my way"
            ));
        });
    }

    #[gpui::test]
    fn a_ready_conversation_opens_once_listed(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let (id, commands) =
                chat.add_offline_account(Protocol::Xmpp, "me@example.net", vec![], cx);
            chat.add_contact("Romeo@Example.net".into());
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Account(AccountCommand::AddContact(address))) if address == "Romeo@Example.net"
            ));
            // Reported ready before it is listed: it opens once listed, and
            // another conversation changing opens nothing.
            let romeo = ConversationId("romeo@example.net".into());
            chat.apply(
                id.clone(),
                BackendEvent::Room(RoomEvent::ConversationReady(romeo.clone())),
                cx,
            );
            assert_eq!(chat.active_conversation, None);
            chat.apply(id.clone(), listed("juliet@example.net"), cx);
            assert_eq!(chat.active_conversation, None);
            chat.apply(id.clone(), listed("romeo@example.net"), cx);
            assert_eq!(chat.active_conversation, Some(romeo.clone()));
            // Once only.
            chat.close_conversation(cx);
            chat.apply(id.clone(), listed("romeo@example.net"), cx);
            assert_eq!(chat.active_conversation, None);
            // Ready when listed already: it opens at once.
            let juliet = ConversationId("juliet@example.net".into());
            chat.apply(
                id.clone(),
                BackendEvent::Room(RoomEvent::ConversationReady(juliet.clone())),
                cx,
            );
            assert_eq!(chat.active_conversation, Some(juliet.clone()));

            while commands.try_recv().is_ok() {}
            chat.answer_contact_request(true);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Account(AccountCommand::AnswerContactRequest { conversation, accept: true }))
                    if conversation == juliet
            ));
            chat.answer_invite(false);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Conversation(ConversationCommand::AnswerInvite { conversation, accept: false }))
                    if conversation == juliet
            ));
        });
    }

    #[gpui::test]
    fn a_joined_invitation_loads_its_history(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let room = ConversationId("!room:example.org".into());
            let mut invited = anemo_core::Conversation::new(
                room.0.clone(),
                "Room",
                anemo_core::ConversationKind::Group,
            );
            invited.invite = Some(anemo_core::Invite {
                inviter: Some("Ana".into()),
                inviter_address: None,
            });
            let (id, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![BackendEvent::Room(RoomEvent::ConversationsReset(vec![
                    invited.clone(),
                ]))],
                cx,
            );
            chat.open_conversation(room.clone(), cx);
            // What the backend answers for an invitation.
            chat.apply(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::HistoryExhausted(room.clone())),
                cx,
            );
            while commands.try_recv().is_ok() {}

            let mut joined = invited;
            joined.invite = None;
            chat.apply(
                id.clone(),
                BackendEvent::Room(RoomEvent::ConversationsReset(vec![joined])),
                cx,
            );
            let timeline = chat.account(&id).unwrap().timelines.get(&room).unwrap();
            assert!(!timeline.at_start && timeline.loading_older);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Conversation(ConversationCommand::LoadOlder(c))) if c == room
            ));
        });
    }

    #[gpui::test]
    fn recovery_progress_is_tracked(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let id = chat.add_demo_account(Protocol::Matrix, "@me:example.org", vec![], cx);
            let recovery = |chat: &ChatState| chat.account(&id).unwrap().recovery.clone();
            chat.recover(&id, "key".into(), cx);
            assert_eq!(recovery(chat), RecoveryTask::Unlocking);
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::RecoveryFailed("wrong".into())),
                cx,
            );
            assert_eq!(recovery(chat), RecoveryTask::Failed("wrong".into()));
            chat.recover(&id, "key".into(), cx);
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::RecoveryUnlocked),
                cx,
            );
            assert_eq!(recovery(chat), RecoveryTask::Unlocked);
            chat.enable_recovery(&id, cx);
            assert_eq!(recovery(chat), RecoveryTask::Enabling);
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::RecoveryKey("EsT".into())),
                cx,
            );
            assert_eq!(recovery(chat), RecoveryTask::NewKey("EsT".into()));
            // Resetting a lost key, with the password, then in the browser.
            chat.reset_recovery(&id, None, cx);
            assert_eq!(recovery(chat), RecoveryTask::Resetting);
            let needs = |auth| BackendEvent::Encryption(EncryptionEvent::ResetNeeds(auth));
            chat.apply(id.clone(), needs(ResetAuth::Password { retry: false }), cx);
            assert_eq!(recovery(chat), RecoveryTask::ResetPassword { retry: false });
            chat.reset_recovery(&id, Some("pw".into()), cx);
            assert_eq!(recovery(chat), RecoveryTask::Resetting);
            let url = "https://auth.example.org/approve";
            chat.apply(id.clone(), needs(ResetAuth::Approve(url.into())), cx);
            assert_eq!(recovery(chat), RecoveryTask::ResetApproval(url.into()));
            chat.apply(
                id.clone(),
                BackendEvent::Encryption(EncryptionEvent::RecoveryKey("EsU".into())),
                cx,
            );
            assert_eq!(recovery(chat), RecoveryTask::NewKey("EsU".into()));
            chat.clear_recovery(&id, cx);
            assert_eq!(recovery(chat), RecoveryTask::Idle);
        });
    }

    #[gpui::test]
    fn details_belong_to_the_open_conversation_and_changes_go_to_it(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let room = ConversationId("garden@rooms.example.net".into());
            let (id, commands) = chat.add_offline_account(
                Protocol::Xmpp,
                "me@example.net",
                vec![listed(&room.0)],
                cx,
            );
            chat.create_room("Garden".into(), true, vec!["romeo@example.net".into()]);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Room(RoomCommand::CreateRoom { name, private: true, invite }))
                    if name == "Garden" && invite == ["romeo@example.net"]
            ));
            let details = ConversationDetails {
                conversation: room.clone(),
                topic: Some("Beans".into()),
                can_rename: true,
                can_set_topic: true,
                can_set_avatar: true,
                can_invite: true,
                can_remove: false,
                nickname: None,
                room: None,
            };
            chat.apply(
                id.clone(),
                BackendEvent::Room(RoomEvent::Details(details.clone())),
                cx,
            );
            assert_eq!(chat.open_details(), None);
            chat.open_conversation(room.clone(), cx);
            assert_eq!(chat.open_details(), Some(&details));

            while commands.try_recv().is_ok() {}
            chat.rename("Allotment".into());
            chat.set_topic("Tomatoes".into());
            chat.invite("juliet@example.net".into());
            let sent: Vec<_> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
            assert!(matches!(
                &sent[..],
                [
                    BackendCommand::Room(RoomCommand::Rename { conversation: a, name }),
                    BackendCommand::Room(RoomCommand::SetTopic { conversation: b, topic }),
                    BackendCommand::Room(RoomCommand::Invite { conversation: c, address }),
                ] if [a, b, c].iter().all(|c| **c == room)
                    && name == "Allotment"
                    && topic == "Tomatoes"
                    && address == "juliet@example.net"
            ));
        });
    }

    #[gpui::test]
    fn identity_changes_show_in_their_conversation_until_cleared(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let room = ConversationId("!room:example.org".into());
            let (id, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![listed(&room.0)],
                cx,
            );
            chat.open_conversation(room.clone(), cx);
            let change = IdentityChange {
                user_id: "@ann:example.org".into(),
                name: "Ann".into(),
                verified_before: false,
            };
            let report = |changes| BackendEvent::Encryption(EncryptionEvent::IdentityChanges {
                conversation: room.clone(),
                changes,
            });
            chat.apply(id.clone(), report(vec![change.clone()]), cx);
            assert_eq!(chat.open_identity_changes(), std::slice::from_ref(&change));
            while commands.try_recv().is_ok() {}
            chat.accept_identity(change.user_id.clone());
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Encryption(EncryptionCommand::AcceptIdentity(user))) if user == change.user_id
            ));
            chat.apply(id.clone(), report(Vec::new()), cx);
            assert!(chat.open_identity_changes().is_empty());
        });
    }

    #[gpui::test]
    fn member_matches_answer_the_open_conversation_and_query(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let room = ConversationId("!room:example.org".into());
            let (id, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![listed(&room.0), listed("!other:example.org")],
                cx,
            );
            chat.open_conversation(room.clone(), cx);
            while commands.try_recv().is_ok() {}
            chat.find_members("an".into());
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Room(RoomCommand::FindMembers { conversation, query }))
                    if conversation == room && query == "an"
            ));
            let ann = Member::new("@ann:example.org", "Ann");
            let found = |conversation: &str, query: &str| {
                BackendEvent::Room(RoomEvent::MemberMatches {
                    conversation: ConversationId(conversation.into()),
                    query: query.into(),
                    members: vec![ann.clone()],
                })
            };
            chat.apply(id.clone(), found("!other:example.org", "an"), cx);
            assert!(chat.member_matches("an").is_empty());
            chat.apply(id.clone(), found(&room.0, "an"), cx);
            assert_eq!(chat.member_matches("an"), std::slice::from_ref(&ann));
            // A stale answer for what the user typed before shows nothing.
            assert!(chat.member_matches("ann").is_empty());
        });
    }

    /// A 1×1 PNG: enough for the header GPUI and the decoder read.
    const PIXEL: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn fetched(commands: &async_channel::Receiver<BackendCommand>) -> Vec<String> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|c| match c {
                BackendCommand::Media(MediaCommand::FetchAvatar(key)) => Some(key),
                _ => None,
            })
            .collect()
    }

    #[gpui::test]
    fn avatars_are_fetched_once_and_shown_when_they_decode(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let (id, commands) =
                chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![], cx);
            while commands.try_recv().is_ok() {}
            let mut room = Conversation::new(
                "!room:example.org",
                "Room",
                anemo_core::ConversationKind::Group,
            );
            room.avatar = Some("mxc://example.org/room".into());
            chat.apply(
                id.clone(),
                BackendEvent::Room(RoomEvent::ConversationUpserted(room.clone())),
                cx,
            );
            chat.apply(
                id.clone(),
                BackendEvent::Room(RoomEvent::ConversationUpserted(room)),
                cx,
            );
            chat.apply(
                id.clone(),
                BackendEvent::Account(AccountEvent::OwnAvatar(Some("mxc://example.org/me".into()))),
                cx,
            );
            assert_eq!(
                fetched(&commands),
                ["mxc://example.org/room", "mxc://example.org/me"]
            );
            let account = chat.account(&id).unwrap();
            assert!(
                account
                    .avatar_image(Some("mxc://example.org/room"))
                    .is_none()
            );
            chat.apply(
                id.clone(),
                BackendEvent::Media(MediaEvent::Avatar {
                    key: "mxc://example.org/room".into(),
                    result: Ok(Arc::new(PIXEL.to_vec())),
                }),
                cx,
            );
            chat.apply(
                id.clone(),
                BackendEvent::Media(MediaEvent::Avatar {
                    key: "mxc://example.org/me".into(),
                    result: Err("gone".into()),
                }),
                cx,
            );
            let account = chat.account(&id).unwrap();
            assert!(
                account
                    .avatar_image(Some("mxc://example.org/room"))
                    .is_some()
            );
            // Initials stand in, and the picture is not asked for again.
            assert!(account.avatar_image(account.avatar.as_deref()).is_none());
            chat.apply(
                id.clone(),
                BackendEvent::Account(AccountEvent::OwnAvatar(Some("mxc://example.org/me".into()))),
                cx,
            );
            assert!(fetched(&commands).is_empty());
        });
    }

    /// The pictures asked for whole, as custom emoji and stickers are.
    fn fetched_images(commands: &async_channel::Receiver<BackendCommand>) -> Vec<String> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|c| match c {
                BackendCommand::Media(MediaCommand::FetchImage(key)) => Some(key),
                _ => None,
            })
            .collect()
    }

    #[gpui::test]
    fn custom_emoji_are_fetched_for_the_picker_messages_and_reactions(cx: &mut TestAppContext) {
        use anemo_core::markup::{Block, BlockKind, Rich, Span, Style};
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let (id, commands) =
                chat.add_offline_account(Protocol::Matrix, "@me:example.org", vec![], cx);
            let room = ConversationId("!room:example.org".into());
            chat.apply(
                id.clone(),
                BackendEvent::Room(RoomEvent::ConversationUpserted(Conversation::new(
                    &room.0,
                    "Room",
                    anemo_core::ConversationKind::Group,
                ))),
                cx,
            );
            chat.open_conversation(room.clone(), cx);
            while commands.try_recv().is_ok() {}

            chat.list_image_packs();
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Media(MediaCommand::ListImagePacks(c))) if c == room
            ));
            let pack = ImagePack {
                id: "!room:example.org/".into(),
                name: "Blobs".into(),
                avatar: Some("mxc://example.org/pack".into()),
                images: vec![anemo_core::PackImage {
                    shortcode: "blob".into(),
                    body: "blob".into(),
                    key: "mxc://example.org/blob".into(),
                    emoticon: true,
                    sticker: true,
                }],
            };
            chat.apply(
                id.clone(),
                BackendEvent::Media(MediaEvent::ImagePacks {
                    conversation: room.clone(),
                    packs: vec![pack.clone()],
                }),
                cx,
            );
            assert_eq!(chat.image_packs(), std::slice::from_ref(&pack));
            assert_eq!(
                fetched_images(&commands),
                ["mxc://example.org/pack", "mxc://example.org/blob"]
            );

            let mut message = Message::text("1", "@ann:example.org", ":cat: :blob:", 1);
            let mut block = Block::new(BlockKind::Paragraph, ":cat: :blob:");
            for (range, key) in [(0..5, "cat"), (6..12, "blob")] {
                block.spans.push(Span {
                    range,
                    style: Style::Emoticon(format!("mxc://example.org/{key}")),
                });
            }
            message.formatted = Some(Rich {
                blocks: vec![block],
            });
            message.reactions = vec![
                anemo_core::Reaction {
                    key: "mxc://example.org/party".into(),
                    count: 1,
                    own: false,
                },
                anemo_core::Reaction {
                    key: "👍".into(),
                    count: 1,
                    own: false,
                },
            ];
            chat.apply(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::TimelineReset {
                    conversation: room.clone(),
                    messages: vec![message],
                }),
                cx,
            );
            // The blob was asked for already.
            assert_eq!(
                fetched_images(&commands),
                ["mxc://example.org/cat", "mxc://example.org/party"]
            );

            chat.send_sticker(pack.id.clone(), "blob".into());
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Message(MessageCommand::SendSticker { conversation, pack, shortcode, thread: None }))
                    if conversation == room && pack == "!room:example.org/" && shortcode == "blob"
            ));
        });
    }

    #[gpui::test]
    fn a_chosen_space_lists_only_its_rooms_while_it_exists(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let (id, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![listed("!a:example.org"), listed("!b:example.org")],
                cx,
            );
            let space = ConversationId("!space:example.org".into());
            let spaces = BackendEvent::Room(RoomEvent::Spaces(vec![Space {
                id: space.clone(),
                name: "Space".into(),
                avatar: None,
                level: 0,
                rooms: vec![ConversationId("!b:example.org".into())],
            }]));
            chat.apply(id.clone(), spaces, cx);
            assert_eq!(chat.listed().count(), 2);
            chat.select_space(Some(space.clone()), cx);
            let names: Vec<&str> = chat.listed().map(|c| c.id.0.as_str()).collect();
            assert_eq!(names, ["!b:example.org"]);

            while commands.try_recv().is_ok() {}
            chat.browse_space(space.clone(), cx);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Room(RoomCommand::ListSpaceRooms { space: s, more: false })) if s == space
            ));
            let child = SpaceChild {
                id: ConversationId("!c:example.org".into()),
                name: "C".into(),
                topic: None,
                avatar: None,
                members: 3,
                joined: false,
                space: false,
                alias: None,
            };
            chat.apply(
                id.clone(),
                BackendEvent::Room(RoomEvent::SpaceRooms {
                    space: space.clone(),
                    rooms: vec![child.clone()],
                    more: true,
                    error: None,
                }),
                cx,
            );
            let listing = chat.space_rooms.as_ref().unwrap();
            assert_eq!(listing.rooms, [child]);
            assert!(listing.more && !listing.loading);

            // Leaving the space shows every conversation again.
            chat.apply(id.clone(), BackendEvent::Room(RoomEvent::Spaces(Vec::new())), cx);
            assert_eq!(chat.space, None);
            assert_eq!(chat.listed().count(), 2);
        });
    }

    #[gpui::test]
    fn search_results_answer_the_open_conversation_and_query(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let room = ConversationId("!room:example.org".into());
            let (id, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![listed(&room.0)],
                cx,
            );
            chat.open_conversation(room.clone(), cx);
            chat.open_search(cx);
            while commands.try_recv().is_ok() {}
            chat.search(" lunch ".into(), cx);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Conversation(ConversationCommand::Search { conversation, query }))
                    if conversation == room && query == "lunch"
            ));
            assert!(chat.search.as_ref().unwrap().loading);
            let results = |query: &str| BackendEvent::Timeline(TimelineEvent::SearchResults {
                conversation: room.clone(),
                query: query.into(),
                messages: vec![Message::text("1", "@ann:example.org", "lunch?", 1)],
                note: Some("Only loaded messages.".into()),
                error: None,
            });
            chat.apply(id.clone(), results("dinner"), cx);
            assert!(chat.search.as_ref().unwrap().messages.is_empty());
            chat.apply(id.clone(), results("lunch"), cx);
            let search = chat.search.as_ref().unwrap();
            assert_eq!(search.messages.len(), 1);
            assert!(!search.loading);
            assert_eq!(search.note.as_deref(), Some("Only loaded messages."));
            chat.close_conversation(cx);
            assert!(chat.search.is_none());
        });
    }

    #[gpui::test]
    fn rooms_in_common_leave_out_the_open_chat(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let direct = ConversationId("!direct:example.org".into());
            let garden = ConversationId("!garden:example.org".into());
            let (id, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![listed(&direct.0), listed(&garden.0)],
                cx,
            );
            chat.open_conversation(direct.clone(), cx);
            while commands.try_recv().is_ok() {}
            let ann = "@ann:example.org";
            chat.list_mutual_rooms(ann.into());
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Account(AccountCommand::ListMutualRooms(user))) if user == ann
            ));
            assert!(chat.mutual_rooms(ann).is_none());
            // A room not in the list, such as one the user left, is not shown.
            let gone = ConversationId("!gone:example.org".into());
            chat.apply(
                id.clone(),
                BackendEvent::Account(AccountEvent::MutualRooms {
                    user: ann.into(),
                    rooms: Some(vec![direct.clone(), garden.clone(), gone]),
                }),
                cx,
            );
            let shown: Vec<ConversationId> = chat
                .mutual_rooms(ann)
                .unwrap()
                .into_iter()
                .map(|c| c.id.clone())
                .collect();
            assert_eq!(shown, [garden]);
            // Where the server can't tell, nothing shows.
            chat.apply(
                id,
                BackendEvent::Account(AccountEvent::MutualRooms {
                    user: ann.into(),
                    rooms: None,
                }),
                cx,
            );
            assert!(chat.mutual_rooms(ann).is_none());
        });
    }

    #[gpui::test]
    fn downloads_show_until_the_file_is_saved(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let room = ConversationId("!room:example.org".into());
            let other = ConversationId("!other:example.org".into());
            let (id, _commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![listed(&room.0), listed(&other.0)],
                cx,
            );
            chat.open_conversation(room.clone(), cx);
            let path = dir.path().join("report.pdf.part");
            chat.save_media("1".into(), path.clone());
            let progress = |conversation: &ConversationId, received| {
                BackendEvent::Media(MediaEvent::DownloadProgress {
                    conversation: conversation.clone(),
                    message_id: "1".into(),
                    received,
                    total: Some(1000),
                })
            };
            chat.apply(id.clone(), progress(&room, 250), cx);
            assert_eq!(chat.download("1"), Some((250, Some(1000))));
            // Another conversation's download is not this one's.
            chat.apply(id.clone(), progress(&other, 900), cx);
            assert_eq!(chat.download("1"), Some((250, Some(1000))));
            chat.apply(id.clone(), BackendEvent::Media(MediaEvent::Saved(path)), cx);
            assert_eq!(chat.download("1"), None);
        });
    }

    #[gpui::test]
    fn link_previews_are_asked_for_and_can_wait_for_the_user(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let room = ConversationId("!room:example.org".into());
            let (id, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![listed(&room.0)],
                cx,
            );
            chat.open_conversation(room.clone(), cx);
            while commands.try_recv().is_ok() {}
            let url = "https://example.org/page";
            chat.apply(
                id.clone(),
                BackendEvent::Timeline(TimelineEvent::TimelineReset {
                    conversation: room.clone(),
                    messages: vec![
                        Message::text("1", "@ann:example.org", format!("see {url}."), 1),
                        Message::text("2", "@ann:example.org", format!("again {url}"), 2),
                    ],
                }),
                cx,
            );
            let asked: Vec<(String, bool)> = std::iter::from_fn(|| commands.try_recv().ok())
                .filter_map(|c| match c {
                    BackendCommand::Media(MediaCommand::FetchLinkPreview { url, asked, .. }) => Some((url, asked)),
                    _ => None,
                })
                .collect();
            assert_eq!(asked, [(url.to_owned(), false)]);
            assert!(matches!(chat.link_preview(url), Some(LinkPreview::Loading)));
            chat.apply(
                id.clone(),
                BackendEvent::Media(MediaEvent::LinkPreview {
                    conversation: room.clone(),
                    url: url.into(),
                    result: LinkPreviewResult::AskFirst,
                }),
                cx,
            );
            assert!(matches!(
                chat.link_preview(url),
                Some(LinkPreview::AskFirst)
            ));
            chat.show_link_preview(url.into());
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Media(MediaCommand::FetchLinkPreview { url: u, asked: true, .. })) if u == url
            ));
            assert!(matches!(chat.link_preview(url), Some(LinkPreview::Loading)));
        });
    }

    fn room(id: &str, change: impl FnOnce(&mut Conversation)) -> BackendEvent {
        let mut conversation = Conversation::new(id, id, anemo_core::ConversationKind::Group);
        change(&mut conversation);
        BackendEvent::Room(RoomEvent::ConversationUpserted(conversation))
    }

    #[gpui::test]
    fn the_list_puts_favourites_first_and_low_priority_last_and_filters(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![
                    room("!low:x", |c| c.low_priority = true),
                    room("!plain:x", |_| {}),
                    room("!fav:x", |c| {
                        c.favourite = true;
                        c.tags = vec!["Work".into()];
                    }),
                    room("!unread:x", |c| c.marked_unread = true),
                ],
                cx,
            );
            let ids = |chat: &ChatState| -> Vec<String> {
                chat.listed().map(|c| c.id.0.clone()).collect()
            };
            let all = ids(chat);
            assert_eq!(all.first().map(String::as_str), Some("!fav:x"));
            assert_eq!(all.last().map(String::as_str), Some("!low:x"));
            assert_eq!(all.len(), 4);
            chat.set_list_filter(ListFilter::Unread, cx);
            assert_eq!(ids(chat), ["!unread:x"]);
            chat.set_list_filter(ListFilter::Favourites, cx);
            assert_eq!(ids(chat), ["!fav:x"]);
            chat.set_list_filter(ListFilter::Tag("Work".into()), cx);
            assert_eq!(ids(chat), ["!fav:x"]);
            chat.set_list_filter(ListFilter::LowPriority, cx);
            assert_eq!(ids(chat), ["!low:x"]);
            assert_eq!(chat.tags(), ["Work"]);
        });
    }

    #[gpui::test]
    fn opening_a_conversation_marked_unread_clears_the_mark(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let id = ConversationId("!r:x".into());
            let (account, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![room(&id.0, |c| c.marked_unread = true)],
                cx,
            );
            chat.open_conversation(id.clone(), cx);
            let sent: Vec<BackendCommand> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
            assert!(sent.iter().any(|c| matches!(
                c,
                BackendCommand::Conversation(ConversationCommand::SetMarkedUnread { conversation, unread: false }) if *conversation == id
            )));
            let listed = chat.account(&account).unwrap().conversations.get(&id).unwrap();
            assert!(!listed.marked_unread);
        });
    }

    #[gpui::test]
    fn pins_directory_and_people_found_land_where_the_ui_reads_them(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::new(dir.path(), false).unwrap();
        let chat = cx.new(|cx| ChatState::new(storage, cx));
        chat.update(cx, |chat, cx| {
            let id = ConversationId("!r:x".into());
            let (account, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![room(&id.0, |_| {})],
                cx,
            );
            chat.open_conversation(id.clone(), cx);
            let mut pinned = Message::text("$p", "@a:x", "Pinned text", 0);
            pinned.event_id = Some("$p".into());
            chat.apply(
                account.clone(),
                BackendEvent::Room(RoomEvent::Pinned {
                    conversation: id.clone(),
                    messages: vec![pinned],
                }),
                cx,
            );
            assert_eq!(chat.open_pinned().len(), 1);

            while commands.try_recv().is_ok() {}
            chat.browse_directory(Some(" ".into()), "garden ".into(), cx);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::Room(RoomCommand::ListPublicRooms { server: None, query, more: false }))
                    if query == "garden"
            ));
            let found = SpaceChild {
                id: ConversationId("!g:x".into()),
                name: "Garden".into(),
                members: 4,
                alias: Some("#garden:x".into()),
                ..Default::default()
            };
            chat.apply(
                account.clone(),
                BackendEvent::Room(RoomEvent::PublicRooms {
                    server: None,
                    query: "garden".into(),
                    rooms: vec![found.clone()],
                    more: true,
                    error: None,
                }),
                cx,
            );
            let directory = chat.directory.as_ref().unwrap();
            assert_eq!(directory.rooms, [found]);
            assert!(directory.more && !directory.loading);
            // An answer to another search is not this one's.
            chat.apply(
                account.clone(),
                BackendEvent::Room(RoomEvent::PublicRooms {
                    server: None,
                    query: "other".into(),
                    rooms: Vec::new(),
                    more: false,
                    error: None,
                }),
                cx,
            );
            assert_eq!(chat.directory.as_ref().unwrap().rooms.len(), 1);

            chat.search_users("a".into());
            assert!(commands.try_recv().is_err(), "one letter is too little");
            chat.search_users("ali".into());
            assert!(
                matches!(commands.try_recv(), Ok(BackendCommand::Account(AccountCommand::SearchUsers(q))) if q == "ali")
            );
            chat.apply(
                account.clone(),
                BackendEvent::Account(AccountEvent::UserMatches {
                    query: "ali".into(),
                    users: vec![Member::new("@alice:x", "Alice")],
                    error: None,
                }),
                cx,
            );
            assert_eq!(chat.user_matches("ali").len(), 1);
            assert!(chat.user_matches("alic").is_empty());
            chat.search_users("ali".into());
            assert!(commands.try_recv().is_err(), "asked already");
        });
    }
}
