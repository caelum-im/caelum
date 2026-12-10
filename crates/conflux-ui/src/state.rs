//! Application state: accounts, their conversations and timelines, fed by
//! backend events.

use async_channel::Sender;
use conflux_core::{
    AccountHandle, AccountId, BackendCommand, BackendEvent, BackendTask, ConversationId,
    ConversationList, LoginRequest, Protocol, Runtime, StartMode, Storage, Timeline, Timelines,
    account_channels,
};
use gpui::{Context, EventEmitter, Task};

#[derive(Clone, Debug, PartialEq)]
pub enum Connection {
    Connecting,
    Online,
    Offline(String),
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
    pub conversations: ConversationList,
    pub timelines: Timelines,
    handle: AccountHandle,
    /// The backend task; `None` for demo accounts, or once shutdown took it.
    task: Option<BackendTask>,
}

impl Account {
    pub fn send(&self, command: BackendCommand) {
        self.handle.send(command);
    }
}

/// Changes views react to beyond a plain re-render.
pub enum ChatEvent {
    /// The timeline of this conversation changed.
    TimelineChanged(AccountId, ConversationId),
    LoginSucceeded(AccountId),
    LoginFailed(String),
}

pub struct ChatState {
    runtime: Runtime,
    storage: Storage,
    events: Sender<(AccountId, BackendEvent)>,
    pub accounts: Vec<Account>,
    pub active_account: Option<AccountId>,
    pub active_conversation: Option<ConversationId>,
    pub error: Option<String>,
    _pump: Task<()>,
}

impl EventEmitter<ChatEvent> for ChatState {}

impl ChatState {
    pub fn new(storage: Storage, cx: &mut Context<Self>) -> Self {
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
            error: None,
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
        state
    }

    /// Starts signing in a new account. Progress arrives as `ChatEvent`s.
    pub fn sign_in(&mut self, request: LoginRequest, cx: &mut Context<Self>) {
        let id = AccountId::generate(request.protocol);
        let protocol = request.protocol;
        let user = request.user.trim().to_owned();
        self.start(id, protocol, user, StartMode::Login(request));
        cx.notify();
    }

    fn start(&mut self, id: AccountId, protocol: Protocol, user_id: String, mode: StartMode) {
        let signing_in = matches!(mode, StartMode::Login(_));
        let (handle, ctx) =
            account_channels(id.clone(), mode, self.events.clone(), self.storage.clone());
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

    pub fn active_timeline(&self) -> Option<&Timeline> {
        let account = self.active()?;
        account.timelines.get(self.active_conversation.as_ref()?)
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
            return;
        }
        self.close_conversation(cx);
        let Some(account_id) = self.active_account.clone() else {
            return;
        };
        let Some(account) = self.account_mut(&account_id) else {
            return;
        };
        account.send(BackendCommand::OpenConversation(conversation.clone()));
        account.send(BackendCommand::MarkRead(conversation.clone()));
        let timeline = account.timelines.entry(conversation.clone());
        if account.protocol == Protocol::Matrix && !timeline.at_start && !timeline.loading_older {
            // The live timeline starts with only what sync delivered; fetch a
            // page of history so the view is not nearly empty.
            timeline.loading_older = true;
            account.send(BackendCommand::LoadOlder(conversation.clone()));
        }
        if let Some(c) = account.conversations.get(&conversation).cloned() {
            let mut c = c;
            c.unread = 0;
            account.conversations.upsert(c);
        }
        self.active_conversation = Some(conversation.clone());
        cx.emit(ChatEvent::TimelineChanged(account_id, conversation));
        cx.notify();
    }

    pub fn close_conversation(&mut self, cx: &mut Context<Self>) {
        if let (Some(conversation), Some(account)) =
            (self.active_conversation.take(), self.active())
        {
            account.send(BackendCommand::CloseConversation(conversation));
        }
        cx.notify();
    }

    pub fn send_text(&mut self, body: String) {
        if let (Some(account), Some(conversation)) = (self.active(), &self.active_conversation) {
            account.send(BackendCommand::SendText {
                conversation: conversation.clone(),
                body,
            });
        }
    }

    pub fn load_older(&mut self, cx: &mut Context<Self>) {
        let Some(conversation) = self.active_conversation.clone() else {
            return;
        };
        let Some(account_id) = self.active_account.clone() else {
            return;
        };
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

    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        if let Some(account) = self.active() {
            account.send(BackendCommand::Logout);
        }
        cx.notify();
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
    #[cfg(feature = "demo")]
    pub fn add_demo_account(
        &mut self,
        protocol: Protocol,
        user_id: &str,
        events: Vec<BackendEvent>,
        cx: &mut Context<Self>,
    ) -> AccountId {
        let id = AccountId::generate(protocol);
        let (handle, _ctx) = account_channels(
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
        id
    }

    fn remove_account(&mut self, id: &AccountId) {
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
            BackendEvent::Status(status) => account.status = status,
            BackendEvent::LoggedIn { user_id } => {
                account.user_id = user_id;
                account.connection = Connection::Online;
                if account.signing_in {
                    account.signing_in = false;
                    self.active_account = Some(id.clone());
                    self.active_conversation = None;
                    cx.emit(ChatEvent::LoginSucceeded(id));
                }
            }
            BackendEvent::LoginFailed(reason) => {
                if account.signing_in {
                    self.remove_account(&id);
                    cx.emit(ChatEvent::LoginFailed(reason));
                } else {
                    account.connection = Connection::Offline(reason.clone());
                    self.error = Some(format!("{}: {reason}", account.user_id));
                }
            }
            BackendEvent::Disconnected(reason) => account.connection = Connection::Offline(reason),
            BackendEvent::ConversationsReset(list) => {
                account.connection = Connection::Online;
                account.conversations.reset(list);
            }
            BackendEvent::ConversationUpserted(mut conversation) => {
                if is_active && active_conversation.as_ref() == Some(&conversation.id) {
                    conversation.unread = 0;
                }
                account.conversations.upsert(conversation);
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
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            BackendEvent::HistoryExhausted(conversation) => {
                let timeline = account.timelines.entry(conversation.clone());
                timeline.at_start = true;
                timeline.loading_older = false;
                cx.emit(ChatEvent::TimelineChanged(id, conversation));
            }
            BackendEvent::Error(message) => self.error = Some(message),
            BackendEvent::LoggedOut => self.remove_account(&id),
        }
    }
}
