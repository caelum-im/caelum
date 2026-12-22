//! Waking for a push while the app does not run. Android starts the process
//! for the push, `im.anemo.app.ConnectionService` hands it here, and the
//! pushed account starts without the UI, notifies what the push was about
//! and stops again a little later. A new push endpoint starts the account
//! the same way, to tell its server, and so does a notification's Mark as
//! read or Reply. An account's stores take one user at a
//! time, so when the activity opens meanwhile, the background run stops
//! before the UI starts its accounts.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anemo_core::{
    AccountEvent, AccountHandle, AccountId, BackendCommand, BackendEvent, BackendTask,
    Conversation, ConversationCommand, ConversationId, Protocol, PushEndpoint, RoomEvent, Runtime,
    StartMode, Storage, account_channels,
};
use anemo_ui::NotificationAction;

/// How long accounts run after the latest push: time to restore the session,
/// catch up and fetch what the push named, waiting for its key if need be.
const LINGER: Duration = Duration::from_secs(30);
/// How long stopping waits for the accounts to finish.
const STOPPING: Duration = Duration::from_secs(10);

struct State {
    /// The UI runs, and has the accounts.
    ui: bool,
    /// Accounts running for pushes.
    background: Option<Background>,
    /// The thread that hands their events on and stops them when no push
    /// came for a while.
    thread: Option<JoinHandle<()>>,
}

static STATE: Mutex<State> = Mutex::new(State {
    ui: false,
    background: None,
    thread: None,
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

struct Background {
    storage: Storage,
    runtime: Runtime,
    events: async_channel::Sender<(AccountId, BackendEvent)>,
    accounts: HashMap<AccountId, (AccountHandle, BackendTask)>,
    until: Arc<Mutex<Instant>>,
    stop: async_channel::Sender<()>,
    /// The Matrix accounts running, whose room counts say what was read.
    matrix: Arc<Mutex<HashSet<AccountId>>>,
}

impl Background {
    /// The handle of a stored account, started if it is not running yet.
    fn account(&mut self, id: &str) -> Option<&AccountHandle> {
        let id = AccountId(id.to_owned());
        if !self.accounts.contains_key(&id) {
            let Some(stored) = self
                .storage
                .load_accounts()
                .into_iter()
                .find(|a| a.id == id)
            else {
                log::warn!("woken for an unknown account");
                return None;
            };
            let (handle, ctx) = account_channels(
                stored.id,
                StartMode::Restore,
                self.events.clone(),
                self.storage.clone(),
            );
            if stored.protocol == Protocol::Matrix {
                self.matrix
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id.clone());
            }
            let task = match stored.protocol {
                Protocol::Matrix => self.runtime.spawn(anemo_matrix::run(ctx)),
                Protocol::Xmpp => self.runtime.spawn(anemo_xmpp::run(ctx)),
            };
            self.accounts.insert(id.clone(), (handle, task));
        }
        self.accounts.get(&id).map(|(handle, _)| handle)
    }

    /// Stops the accounts, keeping their sessions, and waits for them.
    fn shut_down(self) {
        let _ = self.stop.try_send(());
        let mut tasks = Vec::new();
        for (handle, task) in self.accounts.into_values() {
            handle.send(BackendCommand::Shutdown);
            tasks.push(task);
        }
        self.runtime.block_on(async {
            // All stop at once; waiting for each in turn waits for the last.
            let finished = async {
                for task in tasks {
                    task.finished().await;
                }
            };
            if tokio::time::timeout(STOPPING, finished).await.is_err() {
                log::warn!("accounts did not stop in time");
            }
        });
        self.runtime.shutdown(Duration::from_secs(2));
        log::info!("background run stopped");
    }
}

/// A push for the account `instance` arrived with `content`; when the app
/// is open, it is connected and hears of the event itself. Runs on a
/// thread of its own: it may wait for an earlier run to finish stopping.
pub fn push(files_dir: PathBuf, instance: String, content: Vec<u8>) {
    run_for(files_dir, &instance, BackendCommand::Pushed(content));
}

/// The distributor gave the account `instance` a new endpoint, or took it
/// away, while the UI does not run: the account tells its server, as
/// pushes to an old endpoint stop arriving once it expires. Runs on a
/// thread of its own, as [`push`] does.
pub fn endpoint(files_dir: PathBuf, instance: String, endpoint: Option<PushEndpoint>) {
    // The UI asks for the endpoint itself when it starts.
    run_for(files_dir, &instance, BackendCommand::SetPush(endpoint));
}

/// The user pressed Mark as read or Reply on the notification under `tag`.
/// When the UI runs, it has the accounts and takes the answer; otherwise
/// the account starts in the background for it. Runs on a thread of its
/// own, as [`push`] does.
pub fn answer(files_dir: PathBuf, tag: String, action: NotificationAction) {
    let Some((account, conversation, thread)) = anemo_ui::parse_notification_tag(&tag) else {
        log::warn!("answered a notification with an unknown tag");
        return;
    };
    let command = match action.clone() {
        NotificationAction::MarkRead => {
            BackendCommand::Conversation(ConversationCommand::MarkNotificationRead {
                conversation,
                thread,
            })
        }
        NotificationAction::Reply(body) if !body.trim().is_empty() => {
            BackendCommand::Conversation(ConversationCommand::ReplyToNotification {
                conversation,
                thread,
                body: body.trim().to_owned(),
            })
        }
        _ => return,
    };
    if !run_for(files_dir, &account.0, command) {
        crate::android::notification_answered(tag, action);
    }
}

/// Hands `command` to the account `instance`, started in the background
/// unless the UI runs: then it returns `false`, and the UI has the accounts.
fn run_for(files_dir: PathBuf, instance: &str, command: BackendCommand) -> bool {
    let mut state = state();
    loop {
        if state.ui {
            log::info!("the app runs, with the accounts");
            return false;
        }
        if state.background.is_some() {
            break;
        }
        // An earlier run may still be stopping; it must finish first.
        if let Some(thread) = state.thread.take() {
            drop(state);
            let _ = thread.join();
            state = self::state();
            continue;
        }
        match start(files_dir.clone()) {
            Ok((background, thread)) => {
                state.background = Some(background);
                state.thread = Some(thread);
            }
            Err(e) => {
                log::error!("cannot wake for a push: {e:#}");
                return true;
            }
        }
    }
    let Some(background) = state.background.as_mut() else {
        return true;
    };
    *background.until.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now() + LINGER;
    if let Some(account) = background.account(instance) {
        account.send(command);
    }
    true
}

fn start(files_dir: PathBuf) -> anyhow::Result<(Background, JoinHandle<()>)> {
    log::info!("waking the accounts in the background");
    let sealer = Arc::new(crate::keystore::KeystoreSealer);
    let storage = Storage::sealed(files_dir.join("anemo"), sealer)?;
    let runtime = Runtime::new()?;
    let (events, received) = async_channel::unbounded();
    let (stop, stopped) = async_channel::bounded(1);
    let until = Arc::new(Mutex::new(Instant::now() + LINGER));
    let matrix = Arc::new(Mutex::new(HashSet::new()));
    let handle = runtime.handle();
    let thread_until = until.clone();
    let thread_matrix = matrix.clone();
    let thread = std::thread::Builder::new()
        .name("anemo-wake".into())
        .spawn(move || run(handle, received, stopped, thread_until, thread_matrix))?;
    Ok((
        Background {
            storage,
            runtime,
            events,
            accounts: HashMap::new(),
            until,
            stop,
            matrix,
        },
        thread,
    ))
}

/// Shows what the accounts notify until no push came for [`LINGER`], then
/// stops them, unless the UI took them over first.
fn run(
    runtime: tokio::runtime::Handle,
    events: async_channel::Receiver<(AccountId, BackendEvent)>,
    stop: async_channel::Receiver<()>,
    until: Arc<Mutex<Instant>>,
    matrix: Arc<Mutex<HashSet<AccountId>>>,
) {
    let mut rooms: HashMap<AccountId, HashMap<ConversationId, Conversation>> = HashMap::new();
    let is_matrix = |account: &AccountId| {
        matrix
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(account)
    };
    let left = || {
        until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .saturating_duration_since(Instant::now())
    };
    let background = loop {
        let stopped = runtime.block_on(async {
            loop {
                let left = left();
                if left.is_zero() {
                    return false;
                }
                tokio::select! {
                    _ = stop.recv() => return true,
                    _ = tokio::time::sleep(left) => {}
                    event = events.recv() => match event {
                        Ok((account, BackendEvent::Notify(notification))) => {
                            let tag =
                                anemo_ui::notification_tag(&account, &notification.conversation, notification.thread.as_deref());
                            crate::android::show_notification(&tag, &notification);
                        }
                        Ok((_, BackendEvent::Error(e) | BackendEvent::LoginFailed(e))) => {
                            log::warn!("in the background: {e}");
                        }
                        // Kept for the account's next registration.
                        Ok((account, BackendEvent::Account(AccountEvent::PushKey(key)))) => {
                            crate::android::set_push_key(&account.0, key.as_deref());
                        }
                        // Rooms read elsewhere since: the server pushed
                        // the new unread count, and the sync brings it.
                        Ok((account, BackendEvent::Room(RoomEvent::ConversationsReset(list)))) if is_matrix(&account) => {
                            let known = rooms.entry(account.clone()).or_default();
                            for room in list {
                                dismiss_read(&account, known, room);
                            }
                        }
                        Ok((account, BackendEvent::Room(RoomEvent::ConversationUpserted(room)))) if is_matrix(&account) => {
                            dismiss_read(&account, rooms.entry(account.clone()).or_default(), room);
                        }
                        Ok(_) => {}
                        Err(_) => return true,
                    },
                }
            }
        });
        if stopped {
            // The UI took the accounts over.
            return;
        }
        // Pushes extend the time under this lock: one may just have come.
        let mut state = state();
        if left().is_zero() {
            break state.background.take();
        }
    };
    if let Some(background) = background {
        background.shut_down();
        // Nothing runs now, unless the UI or another push started meanwhile.
        let state = state();
        if !state.ui && state.background.is_none() {
            crate::android::keep_alive(false);
        }
    }
}

/// Takes away the notifications of what was read in `room` since the
/// background run last heard of it. Only changes count: the first state of a
/// room may be the one stored when Anemo last ran.
fn dismiss_read(
    account: &AccountId,
    known: &mut HashMap<ConversationId, Conversation>,
    room: Conversation,
) {
    if let Some(old) = known.get(&room.id) {
        for thread in anemo_ui::read_between(old, &room) {
            let tag = anemo_ui::notification_tag(account, &room.id, thread.as_deref());
            crate::android::dismiss_notification(&tag);
        }
    }
    known.insert(room.id.clone(), room);
}

/// The UI is starting: stops a background run, and keeps pushes from
/// starting another, before the UI starts the accounts.
pub fn ui_started() {
    let (background, thread) = {
        let mut state = state();
        state.ui = true;
        (state.background.take(), state.thread.take())
    };
    if let Some(background) = &background {
        let _ = background.stop.try_send(());
    }
    if let Some(thread) = thread {
        let _ = thread.join();
    }
    if let Some(background) = background {
        background.shut_down();
    }
}
