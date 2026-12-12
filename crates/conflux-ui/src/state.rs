//! Application state: accounts, their conversations and timelines, fed by
//! backend events.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_channel::Sender;
use conflux_core::{
    AccountHandle, AccountId, AttachmentKind, BackendCommand, BackendEvent, BackendTask,
    ConversationDetails, ConversationId, ConversationList, ConversationSecurity, EncryptionStatus,
    IdentityChange, KeyTrust, LoginRequest, Member, MessageState, Notification, NotifyLevel,
    Protocol, PushEndpoint, ResetAuth, Runtime, StartMode, Storage, Timeline, Timelines,
    VerificationPeer, VerificationStage, account_channels,
};
use gpui::{Context, EventEmitter, ImageFormat, Task};

#[derive(Clone, Debug, PartialEq)]
pub enum Connection {
    Connecting,
    Online,
    Offline(String),
}

/// Progress of a recovery step started from the UI.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RecoveryTask {
    Grant(conflux_core::LoginGrant),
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
    /// `None` until the backend reports it; XMPP never does yet.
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
    handle: AccountHandle,
    /// The backend task; `None` for demo accounts, or once shutdown took it.
    task: Option<BackendTask>,
}

impl Account {
    pub fn send(&self, command: BackendCommand) {
        self.handle.send(command);
    }
}

/// How long a notice shows.
const NOTICE_SHOWN: std::time::Duration = std::time::Duration::from_secs(5);

/// Changes views react to beyond a plain re-render.
pub enum ChatEvent {
    /// The timeline of this conversation changed.
    TimelineChanged(AccountId, ConversationId),
    /// The preview of a message's image loaded or failed.
    PreviewChanged(AccountId, ConversationId, String),
    LoginSucceeded(AccountId),
    LoginFailed(String),
    /// Sign-in continues on this web page.
    ContinueInBrowser(String),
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
        image: Arc<gpui::Image>,
        /// Width and height in pixels.
        size: (u32, u32),
    },
    Failed(String),
}

impl Preview {
    /// Decodes a downloaded image, if GPUI can draw its format.
    pub fn decode(bytes: &[u8]) -> Preview {
        use imagesize::ImageType;
        let format = match imagesize::image_type(bytes) {
            Ok(ImageType::Png) => ImageFormat::Png,
            Ok(ImageType::Jpeg) => ImageFormat::Jpeg,
            Ok(ImageType::Webp) => ImageFormat::Webp,
            Ok(ImageType::Gif) => ImageFormat::Gif,
            Ok(ImageType::Bmp) => ImageFormat::Bmp,
            Ok(ImageType::Tiff) => ImageFormat::Tiff,
            _ => return Preview::Failed("This image format cannot be shown".to_owned()),
        };
        let Some(size) = imagesize::blob_size(bytes)
            .ok()
            .and_then(|s| Some((u32::try_from(s.width).ok()?, u32::try_from(s.height).ok()?)))
            .filter(|&(w, h)| w > 0 && h > 0)
        else {
            return Preview::Failed("The image is damaged".to_owned());
        };
        Preview::Ready {
            image: Arc::new(gpui::Image::from_bytes(format, bytes.to_vec())),
            size,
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
    pub entries: Vec<conflux_core::ThreadEntry>,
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
    /// Conversations with a system notification showing.
    notified: HashSet<(AccountId, ConversationId, Option<String>)>,
    /// The platform scans QR codes (see [`ChatState::with_camera`]).
    can_scan_qr: bool,
    _pump: Task<()>,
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
        let mut state = Self {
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
            notified: HashSet::new(),
            can_scan_qr,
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
        let _ = std::fs::remove_dir_all(state.staging_dir());
        state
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
        std::fs::create_dir_all(&dir)?;
        // No spaces: XMPP servers put the name in the upload's URL.
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        Ok(dir.join(format!("voice-message-{stamp}.{extension}")))
    }

    /// A new path to save a file at before the platform moves it to the
    /// user's downloads.
    pub fn staging_path(&self) -> std::io::Result<PathBuf> {
        let dir = self.staging_dir();
        std::fs::create_dir_all(&dir)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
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
            Protocol::Matrix => self.runtime.spawn(conflux_matrix::run(ctx)),
            Protocol::Xmpp => self.runtime.spawn(conflux_xmpp::run(ctx)),
        };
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
        self.send_to_open(|conversation| BackendCommand::ListThreads { conversation, more });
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
        account.send(BackendCommand::OpenThread {
            conversation: conversation.clone(),
            root: root.clone(),
        });
        // A thread's timeline starts out with what was cached.
        account.send(BackendCommand::LoadOlderInThread(conversation.clone()));
        let mut timeline = Timeline::default();
        timeline.loading_older = true;
        if self.window_active {
            self.dismiss_notification(&account_id, &conversation, Some(root.clone()), cx);
        }
        self.thread = Some(OpenThread { root, timeline });
        self.marked_read = None;
        self.previews.clear();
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
            self.send_to_open(BackendCommand::CloseThreadList);
        }
        if thread_open {
            self.send_to_open(BackendCommand::CloseThread);
            self.marked_read = None;
            self.previews.clear();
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
            cx.notify();
        }
    }

    pub fn open_conversation(&mut self, conversation: ConversationId, cx: &mut Context<Self>) {
        if self.active_conversation.as_ref() == Some(&conversation) {
            self.close_thread(cx);
            return;
        }
        self.close_conversation(cx);
        let window_active = self.window_active;
        let Some(account_id) = self.active_account.clone() else {
            return;
        };
        let Some(account) = self.account_mut(&account_id) else {
            return;
        };
        account.send(BackendCommand::OpenConversation(conversation.clone()));
        if window_active {
            account.send(BackendCommand::MarkRead(conversation.clone()));
        }
        let shown = window_active.then(|| (account_id.clone(), conversation.clone()));
        let timeline = account.timelines.entry(conversation.clone());
        if account.protocol == Protocol::Matrix && !timeline.at_start && !timeline.loading_older {
            // The live timeline starts with only what sync delivered; fetch a
            // page of history so the view is not nearly empty.
            timeline.loading_older = true;
            account.send(BackendCommand::LoadOlder(conversation.clone()));
        }
        if window_active && let Some(mut c) = account.conversations.get(&conversation).cloned() {
            c.unread = c.thread_unread.values().sum();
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

    /// Chooses what in the open conversation notifies the user.
    pub fn set_notify(&mut self, level: NotifyLevel) {
        self.send_to_open(|conversation| BackendCommand::SetNotify {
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
            account.send(BackendCommand::CloseConversation(conversation));
        }
        self.marked_read = None;
        self.previews.clear();
        cx.notify();
    }

    /// Sends a command about the open conversation to its account.
    fn send_to_open(&self, command: impl FnOnce(ConversationId) -> BackendCommand) {
        if let (Some(account), Some(conversation)) = (self.active(), &self.active_conversation) {
            account.send(command(conversation.clone()));
        }
    }

    pub fn send_text(&mut self, body: String, reply_to: Option<String>, mentions: Vec<Member>) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| BackendCommand::SendText {
            conversation,
            body,
            reply_to,
            mentions,
            thread,
        });
    }

    /// Looks up members of the open group conversation to mention.
    pub fn find_members(&mut self, query: String) {
        self.send_to_open(|conversation| BackendCommand::FindMembers {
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

    pub fn send_file(&mut self, path: PathBuf) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| BackendCommand::SendFile {
            conversation,
            path,
            thread,
        });
    }

    pub fn send_voice(&mut self, path: PathBuf, duration_ms: u64, waveform: Vec<u16>) {
        let thread = self.thread_root();
        self.send_to_open(|conversation| BackendCommand::SendVoice {
            conversation,
            path,
            duration_ms,
            waveform,
            thread,
        });
    }

    pub fn save_media(&mut self, message_id: String, path: PathBuf) {
        self.send_to_open(|conversation| BackendCommand::SaveMedia {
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
            *preview = Preview::decode(image);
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

    /// Loads a message's image at full size, for previews that were not
    /// loaded automatically or failed.
    pub fn load_media(&mut self, message_id: String) {
        self.previews.insert(message_id.clone(), Preview::Loading);
        self.send_to_open(|conversation| BackendCommand::FetchMedia {
            conversation,
            message_id,
            thumbnail: false,
        });
    }

    /// Asks for the previews of the open conversation's images that have
    /// none yet.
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
        let wanted: Vec<String> = timeline
            .messages()
            .iter()
            .filter(|m| {
                m.attachment
                    .as_ref()
                    .is_some_and(|a| a.kind == AttachmentKind::Image)
                    && matches!(
                        m.state,
                        MessageState::Sent | MessageState::Delivered | MessageState::Read
                    )
                    && !self.previews.contains_key(&m.id)
            })
            .map(|m| m.id.clone())
            .collect();
        for message_id in &wanted {
            account.send(BackendCommand::FetchMedia {
                conversation: conversation.clone(),
                message_id: message_id.clone(),
                thumbnail: true,
            });
        }
        for message_id in wanted {
            self.previews.insert(message_id, Preview::Loading);
        }
    }

    pub fn toggle_reaction(&mut self, message_id: String, key: String) {
        self.send_to_open(|conversation| BackendCommand::ToggleReaction {
            conversation,
            message_id,
            key,
        });
    }

    pub fn edit_message(&mut self, message_id: String, body: String) {
        self.send_to_open(|conversation| BackendCommand::EditMessage {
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
            account.send(BackendCommand::CreateRoom {
                name,
                private,
                invite,
            });
        }
    }

    pub fn invite(&mut self, address: String) {
        self.send_to_open(|conversation| BackendCommand::Invite {
            conversation,
            address,
        });
    }

    pub fn rename(&mut self, name: String) {
        self.send_to_open(|conversation| BackendCommand::Rename { conversation, name });
    }

    pub fn set_topic(&mut self, topic: String) {
        self.send_to_open(|conversation| BackendCommand::SetTopic {
            conversation,
            topic,
        });
    }

    pub fn remove_contact(&mut self) {
        self.send_to_open(BackendCommand::RemoveContact);
    }

    pub fn open_security(&self) -> Option<&ConversationSecurity> {
        self.active()?
            .security
            .get(self.active_conversation.as_ref()?)
    }

    pub fn set_encryption(&mut self, enabled: bool) {
        self.send_to_open(|conversation| BackendCommand::SetEncryption {
            conversation,
            enabled,
        });
    }

    pub fn set_key_trust(&mut self, owner: String, device: String, trust: KeyTrust) {
        self.send_to_open(|conversation| BackendCommand::SetKeyTrust {
            conversation,
            owner,
            device,
            trust,
        });
    }

    pub fn delete_message(&mut self, message_id: String) {
        self.send_to_open(|conversation| BackendCommand::DeleteMessage {
            conversation,
            message_id,
        });
    }

    /// Tells the open conversation whether the user is typing. Backends
    /// drop repeats.
    pub fn set_typing(&mut self, typing: bool) {
        self.send_to_open(|conversation| BackendCommand::SetTyping {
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
        account.send(BackendCommand::MarkRead(conversation.clone()));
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
                account.send(BackendCommand::LoadOlderInThread(conversation));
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
        account.send(BackendCommand::LoadOlder(conversation));
        cx.notify();
    }

    pub fn join(&mut self, target: String) {
        if let Some(account) = self.active() {
            account.send(BackendCommand::Join(target));
        }
    }

    /// Adds a contact (XMPP) or starts a direct chat (Matrix) on the
    /// active account. The backend reports the conversation ready.
    pub fn add_contact(&mut self, address: String) {
        if let Some(account) = self.active() {
            account.send(BackendCommand::AddContact(address));
        }
    }

    /// Joins or declines the open conversation's invitation.
    pub fn answer_invite(&mut self, accept: bool) {
        let Some(conversation) = self.active_conversation.clone() else {
            return;
        };
        if let Some(account) = self.active() {
            account.send(BackendCommand::AnswerInvite {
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
            account.send(BackendCommand::LeaveConversation(conversation));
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
                self.open_conversation(conversation, cx);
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
            if active.as_ref() == Some(&id) && account.protocol == Protocol::Matrix {
                timeline.loading_older = true;
                account.send(BackendCommand::LoadOlder(id));
            }
        }
    }

    /// Accepts or declines the open conversation's contact request (XMPP).
    pub fn answer_contact_request(&mut self, accept: bool) {
        let Some(conversation) = self.active_conversation.clone() else {
            return;
        };
        if let Some(account) = self.active() {
            account.send(BackendCommand::AnswerContactRequest {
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
            Some(BackendCommand::Recover(key)),
            |a| a.recovery = RecoveryTask::Unlocking,
            cx,
        );
    }

    pub fn enable_recovery(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::EnableRecovery),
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
            Some(BackendCommand::ResetRecovery { password }),
            |a| a.recovery = RecoveryTask::Resetting,
            cx,
        );
    }

    pub fn login_grant(
        &mut self,
        account: &AccountId,
        action: conflux_core::GrantAction,
        cx: &mut Context<Self>,
    ) {
        self.command(
            account,
            Some(BackendCommand::GrantLogin(action)),
            |a| a.recovery = RecoveryTask::Grant(conflux_core::LoginGrant::Waiting),
            cx,
        );
    }

    pub fn clear_recovery(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        let cancel = self
            .account(account)
            .is_some_and(|a| matches!(a.recovery, RecoveryTask::Grant(_)))
            .then_some(BackendCommand::GrantLogin(
                conflux_core::GrantAction::Cancel,
            ));
        self.command(account, cancel, |a| a.recovery = RecoveryTask::Idle, cx);
    }

    pub fn start_verification(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::StartVerification),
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
            Some(BackendCommand::VerifyUser(user_id)),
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
            account.send(BackendCommand::WithdrawVerification(user_id));
        }
    }

    /// Accepts that someone the user had not verified changed their
    /// identity.
    pub fn accept_identity(&mut self, user_id: String) {
        if let Some(account) = self.active() {
            account.send(BackendCommand::AcceptIdentity(user_id));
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
        self.command(account, Some(BackendCommand::ScannedQr(code)), |_| {}, cx);
    }

    pub fn verify_with_emojis(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::VerifyWithEmojis),
            |a| a.verification = Some(VerificationStage::Starting),
            cx,
        );
    }

    pub fn accept_verification(&mut self, account: &AccountId, cx: &mut Context<Self>) {
        self.command(
            account,
            Some(BackendCommand::AcceptVerification),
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
            Some(BackendCommand::ConfirmVerification(matches)),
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
            running.then_some(BackendCommand::CancelVerification),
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
    fn add_offline_account(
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
            BackendEvent::CanGrantLogin => account.can_grant_login = true,
            BackendEvent::LoginGrant(stage) => {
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
            BackendEvent::Disconnected(reason) => account.connection = Connection::Offline(reason),
            BackendEvent::ConversationsReset(list) => {
                account.connection = Connection::Online;
                let invited = invited(account);
                let read = read_since(account, &list);
                account.conversations.reset(list);
                for (conversation, thread) in read {
                    self.dismiss_notification(&id, &conversation, thread, cx);
                }
                self.joined_from_invites(&id, invited);
                self.open_ready_conversation(cx);
            }
            BackendEvent::ConversationReady(conversation) => {
                self.open_when_listed = Some((id.clone(), conversation, None));
                self.open_ready_conversation(cx);
            }
            BackendEvent::ConversationUpserted(mut conversation) => {
                if is_active && active_conversation.as_ref() == Some(&conversation.id) {
                    conversation.unread = conversation.thread_unread.values().sum();
                }
                let invited = invited(account);
                let read = read_since(account, std::slice::from_ref(&conversation));
                account.conversations.upsert(conversation);
                for (conversation, thread) in read {
                    self.dismiss_notification(&id, &conversation, thread, cx);
                }
                self.joined_from_invites(&id, invited);
                self.open_ready_conversation(cx);
            }
            BackendEvent::ConversationRemoved(conversation) => {
                account.conversations.remove(&conversation);
                if is_active && active_conversation.as_ref() == Some(&conversation) {
                    self.active_conversation = None;
                }
            }
            BackendEvent::TimelineReset {
                conversation,
                messages,
            } => {
                account
                    .timelines
                    .entry(conversation.clone())
                    .reset(messages);
                self.mark_new_messages_read(&id, &conversation);
                self.request_previews(&id, &conversation);
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            BackendEvent::MessagesUpserted {
                conversation,
                messages,
            } => {
                account
                    .timelines
                    .entry(conversation.clone())
                    .upsert(messages);
                self.mark_new_messages_read(&id, &conversation);
                self.request_previews(&id, &conversation);
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            BackendEvent::Media {
                conversation,
                message_id,
                result,
                ..
            } => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if open && self.previews.contains_key(&message_id) {
                    let preview = match result {
                        Ok(bytes) => Preview::decode(&bytes),
                        Err(reason) => Preview::Failed(reason),
                    };
                    self.previews.insert(message_id.clone(), preview);
                    cx.emit(ChatEvent::PreviewChanged(id, conversation, message_id));
                }
            }
            BackendEvent::Receipt {
                conversation,
                message_id,
                state,
            } => {
                let timeline = account.timelines.entry(conversation.clone());
                if timeline.apply_receipt(&message_id, state) {
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            BackendEvent::Typing {
                conversation,
                users,
            } => account.timelines.entry(conversation).typing = users,
            BackendEvent::ThreadList {
                conversation,
                entries,
                more,
                error,
            } => {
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
            BackendEvent::ThreadReset {
                conversation,
                root,
                messages,
            } => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if let Some(thread) = self.thread.as_mut().filter(|t| open && t.root == root) {
                    thread.timeline.reset(messages);
                    self.mark_new_messages_read(&id, &conversation);
                    self.request_previews(&id, &conversation);
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            BackendEvent::ThreadExhausted { conversation, root } => {
                let open = is_active && active_conversation.as_ref() == Some(&conversation);
                if let Some(thread) = self.thread.as_mut().filter(|t| open && t.root == root) {
                    thread.timeline.at_start = true;
                    thread.timeline.loading_older = false;
                    cx.emit(ChatEvent::TimelineChanged(id, conversation));
                }
            }
            BackendEvent::HistoryExhausted(conversation) => {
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
            BackendEvent::Encryption(status) => account.encryption = Some(status),
            BackendEvent::Details(details) => {
                account
                    .details
                    .insert(details.conversation.clone(), details);
            }
            BackendEvent::Security(security) => {
                account
                    .security
                    .insert(security.conversation.clone(), security);
            }
            BackendEvent::VerificationWith(peer) => account.verification_with = peer,
            BackendEvent::Verification(stage) => {
                // The end of a flow the user already closed needs no dialog.
                if !(stage.is_finished() && account.verification.is_none()) {
                    account.verification = Some(stage);
                }
            }
            BackendEvent::RecoveryKey(key) => account.recovery = RecoveryTask::NewKey(key),
            BackendEvent::RecoveryUnlocked => account.recovery = RecoveryTask::Unlocked,
            BackendEvent::RecoveryFailed(reason) => account.recovery = RecoveryTask::Failed(reason),
            BackendEvent::ResetNeeds(ResetAuth::Password { retry }) => {
                account.recovery = RecoveryTask::ResetPassword { retry }
            }
            BackendEvent::ResetNeeds(ResetAuth::Approve(url)) => {
                account.recovery = RecoveryTask::ResetApproval(url)
            }
            BackendEvent::IdentityChanges {
                conversation,
                changes,
            } => {
                if changes.is_empty() {
                    account.identity_changes.remove(&conversation);
                } else {
                    account.identity_changes.insert(conversation, changes);
                }
            }
            BackendEvent::Saved(path) => cx.emit(ChatEvent::Saved(path)),
            BackendEvent::SaveFailed { path, error } => {
                self.error = Some(error);
                cx.emit(ChatEvent::SaveFailed(path));
            }
            BackendEvent::MemberMatches {
                conversation,
                query,
                members,
            } => account.member_matches = Some((conversation, query, members)),
            BackendEvent::LoggedOut => self.remove_account(&id, cx),
            BackendEvent::Notify(notification) => self.notify(id, notification, cx),
            BackendEvent::PushKey(key) => cx.emit(ChatEvent::PushKey(id, key)),
        }
    }
}

/// Reading one thread elsewhere can leave the rest of its room unread.
fn read_since(
    account: &Account,
    updated: &[conflux_core::Conversation],
) -> Vec<(ConversationId, Option<String>)> {
    let mut read = Vec::new();
    for c in updated {
        let Some(old) = account.conversations.get(&c.id) else {
            continue;
        };
        if c.unread == c.thread_unread.values().sum::<u64>()
            && old.unread > old.thread_unread.values().sum::<u64>()
        {
            read.push((c.id.clone(), None));
        }
        for root in old.thread_unread.keys() {
            if !c.thread_unread.contains_key(root) {
                read.push((c.id.clone(), Some(root.clone())));
            }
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
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    use conflux_core::{DeviceTrust, EncryptionStatus, RecoveryStatus};
    use gpui::{AppContext as _, TestAppContext};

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
            chat.apply(id.clone(), BackendEvent::Encryption(status), cx);
            assert_eq!(chat.account(&id).unwrap().encryption, Some(status));

            let incoming = VerificationStage::Incoming {
                device: "Phone".into(),
            };
            chat.apply(id.clone(), BackendEvent::Verification(incoming.clone()), cx);
            assert_eq!(stage(chat, &id), Some(incoming.clone()));

            // Declining closes the dialog, and the cancellation the backend
            // then reports does not reopen it.
            chat.close_verification(&id, cx);
            assert_eq!(stage(chat, &id), None);
            let cancelled = VerificationStage::Cancelled("Verification cancelled.".into());
            chat.apply(
                id.clone(),
                BackendEvent::Verification(cancelled.clone()),
                cx,
            );
            assert_eq!(stage(chat, &id), None);

            // A cancellation from the other side while the dialog is open shows.
            chat.start_verification(&id, cx);
            assert_eq!(stage(chat, &id), Some(VerificationStage::Waiting));
            chat.apply(
                id.clone(),
                BackendEvent::Verification(cancelled.clone()),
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
                BackendEvent::VerificationWith(VerificationPeer::User("Carol".into())),
                cx,
            );
            chat.apply(id.clone(), BackendEvent::Verification(incoming.clone()), cx);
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
            let list = vec![conflux_core::Conversation::new(
                juliet.0.clone(),
                "Juliet",
                conflux_core::ConversationKind::Direct,
            )];
            let (id, commands) = chat.add_offline_account(
                Protocol::Xmpp,
                "me@example.net",
                vec![BackendEvent::ConversationsReset(list)],
                cx,
            );
            let marks = || {
                std::iter::from_fn(|| commands.try_recv().ok())
                    .filter(|c| matches!(c, BackendCommand::MarkRead(_)))
                    .count()
            };
            let message = |chat: &mut ChatState, n: u32, own: bool, cx: &mut Context<ChatState>| {
                let sender = if own {
                    "me@example.net"
                } else {
                    "juliet@example.net"
                };
                let mut m = conflux_core::Message::text(format!("m{n}"), sender, "hi", n.into());
                m.own = own;
                chat.apply(
                    id.clone(),
                    BackendEvent::MessagesUpserted {
                        conversation: juliet.clone(),
                        messages: vec![m],
                    },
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
            let mut c = conflux_core::Conversation::new(
                conversation.0.clone(),
                conversation.0.clone(),
                conflux_core::ConversationKind::Direct,
            );
            c.unread = count;
            chat.update(cx, |chat, cx| {
                chat.apply(id.clone(), BackendEvent::ConversationUpserted(c), cx)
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
        BackendEvent::ConversationUpserted(conflux_core::Conversation::new(
            jid,
            jid,
            conflux_core::ConversationKind::Direct,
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
            assert!(
                std::iter::from_fn(|| commands.try_recv().ok()).any(
                    |cmd| matches!(cmd, BackendCommand::OpenThread { root: r, .. } if r == root)
                )
            );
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
                Ok(BackendCommand::AddContact(address)) if address == "Romeo@Example.net"
            ));
            // Reported ready before it is listed: it opens once listed, and
            // another conversation changing opens nothing.
            let romeo = ConversationId("romeo@example.net".into());
            chat.apply(
                id.clone(),
                BackendEvent::ConversationReady(romeo.clone()),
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
                BackendEvent::ConversationReady(juliet.clone()),
                cx,
            );
            assert_eq!(chat.active_conversation, Some(juliet.clone()));

            while commands.try_recv().is_ok() {}
            chat.answer_contact_request(true);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::AnswerContactRequest { conversation, accept: true })
                    if conversation == juliet
            ));
            chat.answer_invite(false);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::AnswerInvite { conversation, accept: false })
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
            let mut invited = conflux_core::Conversation::new(
                room.0.clone(),
                "Room",
                conflux_core::ConversationKind::Group,
            );
            invited.invite = Some(conflux_core::Invite {
                inviter: Some("Ana".into()),
                inviter_address: None,
            });
            let (id, commands) = chat.add_offline_account(
                Protocol::Matrix,
                "@me:example.org",
                vec![BackendEvent::ConversationsReset(vec![invited.clone()])],
                cx,
            );
            chat.open_conversation(room.clone(), cx);
            // What the backend answers for an invitation.
            chat.apply(id.clone(), BackendEvent::HistoryExhausted(room.clone()), cx);
            while commands.try_recv().is_ok() {}

            let mut joined = invited;
            joined.invite = None;
            chat.apply(
                id.clone(),
                BackendEvent::ConversationsReset(vec![joined]),
                cx,
            );
            let timeline = chat.account(&id).unwrap().timelines.get(&room).unwrap();
            assert!(!timeline.at_start && timeline.loading_older);
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::LoadOlder(c)) if c == room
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
            chat.apply(id.clone(), BackendEvent::RecoveryFailed("wrong".into()), cx);
            assert_eq!(recovery(chat), RecoveryTask::Failed("wrong".into()));
            chat.recover(&id, "key".into(), cx);
            chat.apply(id.clone(), BackendEvent::RecoveryUnlocked, cx);
            assert_eq!(recovery(chat), RecoveryTask::Unlocked);
            chat.enable_recovery(&id, cx);
            assert_eq!(recovery(chat), RecoveryTask::Enabling);
            chat.apply(id.clone(), BackendEvent::RecoveryKey("EsT".into()), cx);
            assert_eq!(recovery(chat), RecoveryTask::NewKey("EsT".into()));
            // Resetting a lost key, with the password, then in the browser.
            chat.reset_recovery(&id, None, cx);
            assert_eq!(recovery(chat), RecoveryTask::Resetting);
            let needs = |auth| BackendEvent::ResetNeeds(auth);
            chat.apply(id.clone(), needs(ResetAuth::Password { retry: false }), cx);
            assert_eq!(recovery(chat), RecoveryTask::ResetPassword { retry: false });
            chat.reset_recovery(&id, Some("pw".into()), cx);
            assert_eq!(recovery(chat), RecoveryTask::Resetting);
            let url = "https://auth.example.org/approve";
            chat.apply(id.clone(), needs(ResetAuth::Approve(url.into())), cx);
            assert_eq!(recovery(chat), RecoveryTask::ResetApproval(url.into()));
            chat.apply(id.clone(), BackendEvent::RecoveryKey("EsU".into()), cx);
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
                Ok(BackendCommand::CreateRoom { name, private: true, invite })
                    if name == "Garden" && invite == ["romeo@example.net"]
            ));
            let details = ConversationDetails {
                conversation: room.clone(),
                topic: Some("Beans".into()),
                can_rename: true,
                can_set_topic: true,
                can_invite: true,
                can_remove: false,
            };
            chat.apply(id.clone(), BackendEvent::Details(details.clone()), cx);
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
                    BackendCommand::Rename { conversation: a, name },
                    BackendCommand::SetTopic { conversation: b, topic },
                    BackendCommand::Invite { conversation: c, address },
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
            let report = |changes| BackendEvent::IdentityChanges {
                conversation: room.clone(),
                changes,
            };
            chat.apply(id.clone(), report(vec![change.clone()]), cx);
            assert_eq!(chat.open_identity_changes(), std::slice::from_ref(&change));
            while commands.try_recv().is_ok() {}
            chat.accept_identity(change.user_id.clone());
            assert!(matches!(
                commands.try_recv(),
                Ok(BackendCommand::AcceptIdentity(user)) if user == change.user_id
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
                Ok(BackendCommand::FindMembers { conversation, query })
                    if conversation == room && query == "an"
            ));
            let ann = Member {
                id: "@ann:example.org".into(),
                name: "Ann".into(),
            };
            let found = |conversation: &str, query: &str| BackendEvent::MemberMatches {
                conversation: ConversationId(conversation.into()),
                query: query.into(),
                members: vec![ann.clone()],
            };
            chat.apply(id.clone(), found("!other:example.org", "an"), cx);
            assert!(chat.member_matches("an").is_empty());
            chat.apply(id.clone(), found(&room.0, "an"), cx);
            assert_eq!(chat.member_matches("an"), std::slice::from_ref(&ann));
            // A stale answer for what the user typed before shows nothing.
            assert!(chat.member_matches("ann").is_empty());
        });
    }
}
