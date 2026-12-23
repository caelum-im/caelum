//! Waking for a push while the app does not run. Android starts the process
//! for the push, `im.anemo.app.ConnectionService` hands it here, and the
//! pushed account starts without the UI, notifies what the push was about
//! and stops again a little later. A new push endpoint starts the account
//! the same way, to tell its server, and so does a notification's Mark as
//! read, Reply or Decline. A call rings here too; to take it, the app opens.
//! An account's stores take one user at a
//! time, so when the activity opens meanwhile, the background run stops
//! before the UI starts its accounts.
//!
//! Where the user chose to stay connected while the app is closed, a
//! background run starts every account and goes on until the UI starts.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anemo_core::{
    AccountEvent, AccountHandle, AccountId, BackendCommand, BackendEvent, BackendTask, CallCommand,
    CallEnd, CallEvent, CallId, Conversation, ConversationCommand, ConversationId, IncomingCall,
    Protocol, PushEndpoint, RoomEvent, Runtime, StartMode, Storage, account_channels,
};
use anemo_ui::NotificationAction;

/// How long accounts run after the latest push: time to restore the session,
/// catch up and fetch what the push named, waiting for its key if need be.
const LINGER: Duration = Duration::from_secs(30);
/// How long they run at least once a call rings, to hear that it is over.
const RINGS: Duration = Duration::from_secs(100);
/// How long stopping waits for the accounts to finish.
const STOPPING: Duration = Duration::from_secs(10);
/// When staying connected, how long after a Matrix account failed to start,
/// as without a network, it starts again: the first time, and at most.
const RETRY: (Duration, Duration) = (Duration::from_secs(15), Duration::from_secs(5 * 60));

/// Why the loop in [`run`] has to act.
enum Next {
    /// The UI took the accounts over.
    TakenOver,
    /// No push came for a while.
    Idle,
    /// An account that failed to start is due again.
    Restart(AccountId),
}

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

/// The calls that ring in the background run.
static RINGING: Mutex<Vec<(AccountId, IncomingCall)>> = Mutex::new(Vec::new());

fn ringing() -> std::sync::MutexGuard<'static, Vec<(AccountId, IncomingCall)>> {
    RINGING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Tells of someone who calls, or that they no longer do.
fn call_event(account: AccountId, event: CallEvent) {
    match event {
        CallEvent::Incoming(call) => {
            let told = call.notification(None);
            let tag =
                anemo_core::notification_tag(&account, &told.conversation, told.thread.as_deref());
            ringing().push((account, call));
            crate::calls::ring(true);
            crate::android::show_notification(&tag, &told);
        }
        CallEvent::Ended { call, reason } => {
            if let Some((account, call)) = rings_no_more(&call)
                && reason == CallEnd::Missed
            {
                let told = call.missed(None);
                let tag = anemo_core::notification_tag(
                    &account,
                    &told.conversation,
                    told.thread.as_deref(),
                );
                crate::android::show_notification(&tag, &told);
            }
        }
        // The rest is for those in a call.
        _ => {}
    }
}

/// Stops ringing for a call, if it does, and gives it back.
fn rings_no_more(id: &CallId) -> Option<(AccountId, IncomingCall)> {
    let mut ringing = ringing();
    let at = ringing.iter().position(|(_, call)| call.call == *id)?;
    let (account, call) = ringing.remove(at);
    let thread = anemo_core::call_thread(id);
    let tag = anemo_core::notification_tag(&account, &call.conversation, Some(&thread));
    crate::android::dismiss_notification(&tag);
    crate::calls::ring(!ringing.is_empty());
    Some((account, call))
}

struct Background {
    storage: Storage,
    runtime: Runtime,
    events: async_channel::Sender<(AccountId, BackendEvent)>,
    accounts: HashMap<AccountId, (AccountHandle, BackendTask)>,
    /// When to stop, unless a push comes before; `None` to stay connected.
    until: Option<Arc<Mutex<Instant>>>,
    stop: async_channel::Sender<()>,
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
            let task = match stored.protocol {
                Protocol::Matrix => self.runtime.spawn(anemo_matrix::run(ctx)),
                Protocol::Xmpp => self.runtime.spawn(anemo_xmpp::run(ctx)),
            };
            if self.until.is_none() {
                // Nobody looks: what is not urgent may wait.
                handle.send(BackendCommand::SetInForeground(false));
                // As for a push: messages that waited on the server
                // notify, however old.
                handle.send(BackendCommand::Pushed(Vec::new()));
            }
            self.accounts.insert(id.clone(), (handle, task));
        }
        self.accounts.get(&id).map(|(handle, _)| handle)
    }

    /// Starts an account again whose task ended. XMPP accounts end only when
    /// the server refuses the password, and otherwise connect again
    /// themselves.
    fn restart(&mut self, id: &AccountId) {
        let matrix = self
            .storage
            .load_accounts()
            .iter()
            .any(|a| &a.id == id && a.protocol == Protocol::Matrix);
        if matrix {
            self.accounts.remove(id);
            self.account(&id.0);
        }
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

/// The user pressed Mark as read, Reply, Decline or Hang up on the
/// notification under `tag`.
/// When the UI runs, it has the accounts and takes the answer; otherwise
/// the account starts in the background for it. Runs on a thread of its
/// own, as [`push`] does.
pub fn answer(files_dir: PathBuf, tag: String, action: NotificationAction) {
    let Some((account, conversation, thread)) = anemo_core::parse_notification_tag(&tag) else {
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
        NotificationAction::Decline => {
            let Some(call) = thread.as_deref().and_then(anemo_core::called) else {
                return;
            };
            rings_no_more(&call);
            BackendCommand::Call(CallCommand::Decline(call))
        }
        _ => return,
    };
    if !run_for(files_dir, &account.0, command) {
        crate::android::notification_answered(tag, action);
    }
}

/// Runs every account in the background until the UI starts, where the user
/// chose to stay connected. Runs on a thread of its own, as [`push`] does.
pub fn stay(files_dir: PathBuf) {
    in_background(files_dir, |_| {});
}

/// Hands `command` to the account `instance`, started in the background
/// unless the UI runs: then it returns `false`, and the UI has the accounts.
fn run_for(files_dir: PathBuf, instance: &str, command: BackendCommand) -> bool {
    in_background(files_dir, |background| {
        if let Some(account) = background.account(instance) {
            account.send(command);
        }
    })
}

/// Calls `f` with the background run, started if there is none, unless the
/// UI runs: then it returns `false`.
fn in_background(files_dir: PathBuf, f: impl FnOnce(&mut Background)) -> bool {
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
                log::error!("cannot run in the background: {e:#}");
                crate::android::keep_alive(false);
                return true;
            }
        }
    }
    let Some(background) = state.background.as_mut() else {
        return true;
    };
    if let Some(until) = &background.until {
        let mut until = until.lock().unwrap_or_else(|e| e.into_inner());
        *until = (*until).max(Instant::now() + LINGER);
    }
    f(background);
    true
}

fn start(files_dir: PathBuf) -> anyhow::Result<(Background, JoinHandle<()>)> {
    let stay = crate::android::background_state().stay_connected;
    log::info!(
        "waking the accounts in the background{}",
        if stay { ", to stay connected" } else { "" }
    );
    let sealer = Arc::new(crate::keystore::KeystoreSealer);
    let storage = Storage::sealed(files_dir.join("anemo"), sealer)?;
    if stay && storage.load_accounts().is_empty() {
        anyhow::bail!("no account to connect");
    }
    let runtime = Runtime::new()?;
    let (events, received) = async_channel::unbounded();
    let (stop, stopped) = async_channel::bounded(1);
    let until = (!stay).then(|| Arc::new(Mutex::new(Instant::now() + LINGER)));
    let handle = runtime.handle();
    let thread_until = until.clone();
    let thread = std::thread::Builder::new()
        .name("anemo-wake".into())
        .spawn(move || run(handle, received, stopped, thread_until))?;
    let mut background = Background {
        storage,
        runtime,
        events,
        accounts: HashMap::new(),
        until,
        stop,
    };
    if stay {
        for stored in background.storage.load_accounts() {
            background.account(&stored.id.0);
        }
    }
    Ok((background, thread))
}

/// Shows what the accounts notify until no push came for [`LINGER`], then
/// stops them, unless the UI took them over first. Without `until`, only the
/// UI ends it.
fn run(
    runtime: tokio::runtime::Handle,
    events: async_channel::Receiver<(AccountId, BackendEvent)>,
    stop: async_channel::Receiver<()>,
    until: Option<Arc<Mutex<Instant>>>,
) {
    let mut rooms: HashMap<AccountId, HashMap<ConversationId, Conversation>> = HashMap::new();
    let left = || match &until {
        Some(until) => until
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .saturating_duration_since(Instant::now()),
        None => Duration::from_secs(24 * 60 * 60),
    };
    // Accounts to start again, and how long they waited.
    let mut due: HashMap<AccountId, Instant> = HashMap::new();
    let mut waits: HashMap<AccountId, Duration> = HashMap::new();
    let background = loop {
        let next = runtime.block_on(async {
            loop {
                let left = left();
                if left.is_zero() {
                    return Next::Idle;
                }
                let first = due.iter().min_by_key(|(_, at)| **at);
                let restart = first.map(|(id, at)| (id.clone(), *at));
                let sleep = restart.as_ref().map_or(left, |(_, at)| {
                    at.saturating_duration_since(Instant::now()).min(left)
                });
                tokio::select! {
                    _ = stop.recv() => return Next::TakenOver,
                    _ = tokio::time::sleep(sleep) => {
                        if let Some((id, at)) = restart && at <= Instant::now() {
                            return Next::Restart(id);
                        }
                    }
                    event = events.recv() => match event {
                        Ok((account, BackendEvent::Notify(notification))) => {
                            let tag =
                                anemo_core::notification_tag(&account, &notification.conversation, notification.thread.as_deref());
                            crate::android::show_notification(&tag, &notification);
                        }
                        Ok((account, BackendEvent::Call(event))) => {
                            if let (Some(until), CallEvent::Incoming(_)) = (&until, &event) {
                                let mut until = until.lock().unwrap_or_else(|e| e.into_inner());
                                *until = (*until).max(Instant::now() + RINGS);
                            }
                            call_event(account, event);
                        }
                        Ok((account, BackendEvent::LoginFailed(e))) => {
                            log::warn!("in the background: {e}");
                            if until.is_none() {
                                let wait = waits
                                    .get(&account)
                                    .map_or(RETRY.0, |last| (*last * 2).min(RETRY.1));
                                waits.insert(account.clone(), wait);
                                due.insert(account, Instant::now() + wait);
                            }
                        }
                        Ok((account, BackendEvent::LoggedIn { .. })) => {
                            waits.remove(&account);
                        }
                        Ok((_, BackendEvent::Error(e))) => {
                            log::warn!("in the background: {e}");
                        }
                        // Kept for the account's next registration.
                        Ok((account, BackendEvent::Account(AccountEvent::PushKey(key)))) => {
                            crate::android::set_push_key(&account.0, key.as_deref());
                        }
                        // Chats read elsewhere since: the sync brings the
                        // new unread count, which Matrix servers push, too.
                        Ok((account, BackendEvent::Room(RoomEvent::ConversationsReset(list)))) => {
                            let known = rooms.entry(account.clone()).or_default();
                            for room in list {
                                dismiss_read(&account, known, room);
                            }
                        }
                        Ok((account, BackendEvent::Room(RoomEvent::ConversationUpserted(room)))) => {
                            dismiss_read(&account, rooms.entry(account.clone()).or_default(), room);
                        }
                        Ok(_) => {}
                        Err(_) => return Next::TakenOver,
                    },
                }
            }
        });
        match next {
            Next::TakenOver => return,
            Next::Restart(id) => {
                due.remove(&id);
                if let Some(background) = &mut state().background {
                    background.restart(&id);
                }
            }
            Next::Idle => {
                // Pushes extend the time under this lock: one may just have
                // come.
                let mut state = state();
                if left().is_zero() {
                    break state.background.take();
                }
            }
        }
    };
    if let Some(background) = background {
        background.shut_down();
        stop_ringing();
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
        for thread in anemo_core::read_between(old, &room) {
            let tag = anemo_core::notification_tag(account, &room.id, thread.as_deref());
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
    // The accounts tell the UI of the calls that still ring.
    stop_ringing();
}

fn stop_ringing() {
    let ids: Vec<CallId> = ringing().iter().map(|(_, c)| c.call.clone()).collect();
    for id in ids {
        rings_no_more(&id);
    }
}
