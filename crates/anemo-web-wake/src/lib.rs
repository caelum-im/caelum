//! Waking for a push while no Anemo tab is open in the browser.
//!
//! The service worker (`sw.js` of anemo-web) loads this module, which holds
//! the backends without the UI, and calls [`wake`] with the push. The
//! pushed account starts, notifies what the push was about, and stops
//! again. An account's stores take one user at a time: the worker holds the
//! web lock that the tabs share while it runs, and calls [`stop`] as soon
//! as a tab wants it.
//!
//! Where a passphrase seals the secrets, nothing can be read here, and the
//! worker says only that a message came.
#![cfg(target_family = "wasm")]

#[path = "../../anemo-web/src/logging.rs"]
mod logging;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use anemo_core::rt::time::{Instant, sleep, timeout};
use anemo_core::{
    AccountHandle, AccountId, BackendCommand, BackendEvent, CallEnd, CallEvent, CallId,
    Conversation, ConversationId, IncomingCall, Notification, Protocol, RoomEvent, StartMode,
    Storage, account_channels, notification_tag, read_between,
};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

/// How long the account goes on after it notified: more may have come with
/// the message that was pushed.
const QUIET: Duration = Duration::from_secs(3);
/// How long it goes on for a push that comes after it notified. The message
/// may be the one it notified, and another account may wait for its turn.
const MORE: Duration = Duration::from_secs(8);
/// How long to wait for the browser to show a notification. Firefox never
/// answers for one that replaces another that it has just shown.
const SHOWING: Duration = Duration::from_secs(1);
/// How long stopping waits for the account to finish.
const STOPPING: Duration = Duration::from_secs(5);

/// An account that runs.
struct Running {
    handle: AccountHandle,
    /// When to stop at the latest.
    until: Rc<Cell<Instant>>,
    /// Whether it notified anything yet.
    shown: Rc<Cell<bool>>,
    stop: async_channel::Sender<()>,
}

thread_local! {
    static RUNNING: RefCell<Option<Running>> = const { RefCell::new(None) };
}

/// Starts `account` for a push with `content`, for `ms` milliseconds at
/// most. Hands each notification to `show`, as its tag, title, text and the
/// URL of its picture, if any, and takes one back with the tag alone;
/// `show` answers with a promise. Returns whether any was shown.
#[wasm_bindgen]
pub async fn wake(
    account: String,
    content: Vec<u8>,
    ms: u32,
    show: js_sys::Function,
) -> Result<bool, JsValue> {
    logging::init();
    anemo_core::fs::load().await?;
    let shown = run(AccountId(account), content, ms, &show).await;
    anemo_core::fs::close();
    shown.map_err(|e| JsValue::from_str(&e))
}

/// Hands another push to the account that runs. Returns `false` if none
/// does.
#[wasm_bindgen]
pub fn pushed(content: Vec<u8>, ms: u32) -> bool {
    RUNNING.with_borrow(|running| {
        let Some(running) = running else {
            return false;
        };
        let end = after(ms);
        running.until.set(if running.shown.get() {
            end.min(Instant::now() + MORE)
        } else {
            end
        });
        running.handle.send(BackendCommand::Pushed(content));
        true
    })
}

/// Stops the account, as a tab wants to start it.
#[wasm_bindgen]
pub fn stop() {
    RUNNING.with_borrow(|running| {
        if let Some(running) = running {
            let _ = running.stop.try_send(());
        }
    });
}

fn after(ms: u32) -> Instant {
    Instant::now() + Duration::from_millis(ms.into())
}

async fn run(
    account: AccountId,
    content: Vec<u8>,
    ms: u32,
    show: &js_sys::Function,
) -> Result<bool, String> {
    let root = Storage::default_root().ok_or("no data directory")?;
    if Storage::locked(&root) {
        log::info!("the accounts are locked");
        return Ok(false);
    }
    let storage = Storage::new(root, false).map_err(|e| format!("{e:#}"))?;
    let accounts = storage.load_accounts();
    let Some(stored) = accounts.into_iter().find(|a| a.id == account) else {
        return Err("a push for an unknown account".into());
    };
    let (events, received) = async_channel::unbounded();
    let (handle, ctx) = account_channels(account.clone(), StartMode::Restore, events, storage);
    let mut task = match stored.protocol {
        Protocol::Matrix => anemo_core::rt::spawn(anemo_matrix::run(ctx)),
        Protocol::Xmpp => anemo_core::rt::spawn(anemo_xmpp::run(ctx)),
    };
    handle.send(BackendCommand::Pushed(content));
    let until = Rc::new(Cell::new(after(ms)));
    let shown = Rc::new(Cell::new(false));
    let (stop, stopped) = async_channel::bounded(1);
    RUNNING.set(Some(Running {
        handle: handle.clone(),
        until: until.clone(),
        shown: shown.clone(),
        stop,
    }));

    let mut rooms: HashMap<ConversationId, Conversation> = HashMap::new();
    let mut ringing: HashMap<CallId, IncomingCall> = HashMap::new();
    loop {
        let left = until.get().saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let event = tokio::select! {
            _ = stopped.recv() => break,
            _ = sleep(left) => continue,
            event = received.recv() => event,
        };
        match event {
            Ok((_, BackendEvent::Notify(notification))) => {
                if notify(show, &account, &notification).await {
                    shown.set(true);
                }
                if ringing.is_empty() {
                    until.set(until.get().min(Instant::now() + QUIET));
                }
            }
            // Read elsewhere since.
            Ok((_, BackendEvent::Room(RoomEvent::ConversationsReset(list)))) => {
                for room in list {
                    dismiss_read(show, &account, &mut rooms, room).await;
                }
            }
            Ok((_, BackendEvent::Call(CallEvent::Incoming(call)))) => {
                if notify(show, &account, &call.notification(None)).await {
                    shown.set(true);
                }
                // It rings for as long as there is time.
                ringing.insert(call.call.clone(), call);
            }
            Ok((_, BackendEvent::Call(CallEvent::Ended { call, reason }))) => {
                if let Some(call) = ringing.remove(&call) {
                    let rang = call.notification(None);
                    let tag =
                        notification_tag(&account, &rang.conversation, rang.thread.as_deref());
                    self::call(show, &tag, None).await;
                    if reason == CallEnd::Missed {
                        let name = rooms.get(&call.conversation).map(|room| room.name.clone());
                        notify(show, &account, &call.missed(name)).await;
                    }
                }
            }
            Ok((_, BackendEvent::Room(RoomEvent::ConversationUpserted(room)))) => {
                dismiss_read(show, &account, &mut rooms, room).await;
            }
            Ok((_, BackendEvent::LoginFailed(e))) => {
                log::warn!("in the service worker: {e}");
                break;
            }
            Ok((_, BackendEvent::Error(e))) => log::warn!("in the service worker: {e}"),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    // A push from here on needs a run of its own.
    RUNNING.take();
    handle.send(BackendCommand::Shutdown);
    if timeout(STOPPING, &mut task).await.is_err() {
        log::warn!("the account did not stop in time");
        task.abort();
    }
    Ok(shown.get())
}

async fn notify(show: &js_sys::Function, account: &AccountId, of: &Notification) -> bool {
    let tag = notification_tag(account, &of.conversation, of.thread.as_deref());
    call(show, &tag, Some(of)).await
}

/// Takes away the notifications of what was read in `room` since this run
/// last heard of it. Only changes count: the first state of a room may be
/// the one stored when Anemo last ran.
async fn dismiss_read(
    show: &js_sys::Function,
    account: &AccountId,
    known: &mut HashMap<ConversationId, Conversation>,
    room: Conversation,
) {
    if let Some(old) = known.get(&room.id) {
        for thread in read_between(old, &room) {
            let tag = notification_tag(account, &room.id, thread.as_deref());
            call(show, &tag, None).await;
        }
    }
    known.insert(room.id.clone(), room);
}

/// Has the worker show a notification under `tag`, or take it away. Returns
/// whether that worked.
async fn call(show: &js_sys::Function, tag: &str, content: Option<&Notification>) -> bool {
    let text = |text: Option<String>| text.map_or(JsValue::UNDEFINED, JsValue::from);
    let title = text(content.map(|n| n.title.clone()));
    let body = text(content.map(Notification::body));
    let picture = text(content.and_then(Notification::picture_url));
    let rings = content.is_some_and(|n| n.call);
    let told = js_sys::Array::of5(&tag.into(), &title, &body, &picture, &rings.into());
    let answer = match show.apply(&JsValue::NULL, &told) {
        Ok(answer) => answer,
        Err(e) => {
            log::warn!("cannot notify: {e:?}");
            return false;
        }
    };
    let Ok(promise) = answer.dyn_into::<js_sys::Promise>() else {
        return true;
    };
    match timeout(SHOWING, JsFuture::from(promise)).await {
        Ok(Ok(_)) | Err(_) => true,
        Ok(Err(e)) => {
            log::warn!("cannot notify: {e:?}");
            false
        }
    }
}
