// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Web Push: messages that come while no Caelum tab is open.
//!
//! Each account gets a service worker registration of its own (`sw.js`),
//! and with it a push subscription. The browser ties a subscription to the
//! key its pushes are signed with (VAPID), and accounts may use different
//! app servers. An XMPP account's app server says its key over XMPP, which
//! the backend passes on. For Matrix accounts it is the push gateway that
//! `index.html` names, asked over HTTP.
//!
//! The registrations also show the notifications of an open tab: on phones,
//! browsers let only service workers do that.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use caelum_core::{PushEndpoint, PushKeys};
use caelum_ui::{
    ANSWER_ACTION, DECLINE_ACTION, NotificationAction, NotificationResponse, PushHooks,
};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{PushSubscription, ServiceWorkerContainer, ServiceWorkerRegistration};

/// The service worker's script, next to the page.
const WORKER: &str = "sw.js";
/// The `<meta>` of the page with the Matrix push gateway's address.
const GATEWAY_META: &str = "meta[name=push-gateway]";
/// How long to wait before trying again to set push up, at first and at most.
const RETRY: Duration = Duration::from_secs(30);
const MAX_RETRY: Duration = Duration::from_secs(60 * 60);
/// How long a new service worker has to start.
const START_ATTEMPTS: u32 = 100;
const START_POLL: Duration = Duration::from_millis(100);

type Endpoint = (String, Option<PushEndpoint>);

/// Push for the accounts signed in, shared by the page's hooks.
#[derive(Clone)]
pub struct WebPush(Rc<Inner>);

struct Inner {
    workers: ServiceWorkerContainer,
    accounts: RefCell<HashMap<String, Account>>,
    endpoints: async_channel::Sender<Endpoint>,
    /// Counts the attempts, so that a newer one ends those before.
    attempts: Cell<u64>,
}

#[derive(Default)]
struct Account {
    /// The key of an XMPP account's app server, or `Some(None)` if it has
    /// none, once known.
    key: Option<Option<String>>,
    registration: Option<ServiceWorkerRegistration>,
    attempt: u64,
}

impl WebPush {
    /// Push and what the UI needs for it, unless the browser has no service
    /// workers or no notifications, as in some private windows. What the
    /// user clicks goes to `actions`.
    pub fn start(
        actions: async_channel::Sender<NotificationResponse>,
    ) -> Option<(Self, PushHooks)> {
        let window = web_sys::window()?;
        let has = |of: &JsValue, name: &str| js_sys::Reflect::has(of, &name.into()) == Ok(true);
        let navigator = window.navigator();
        if !has(&navigator, "serviceWorker")
            || !has(&window, "PushManager")
            || !has(&window, "Notification")
        {
            log::info!("no push in this browser");
            return None;
        }
        let (sender, endpoints) = async_channel::unbounded();
        let push = Self(Rc::new(Inner {
            workers: navigator.service_worker(),
            accounts: RefCell::default(),
            endpoints: sender,
            attempts: Cell::new(0),
        }));
        push.listen(&window, actions);
        let (registering, keyed) = (push.clone(), push.clone());
        // The page has one thread; the hooks' types serve the native apps.
        #[allow(clippy::arc_with_non_send_sync)]
        let hooks = PushHooks {
            register: Arc::new(move |account: &str, on: bool| registering.register(account, on)),
            key: Arc::new(move |account: &str, key: Option<&str>| keyed.set_key(account, key)),
            endpoints,
        };
        Some((push, hooks))
    }

    /// What the service worker says, and the page coming back into view.
    fn listen(
        &self,
        window: &web_sys::Window,
        actions: async_channel::Sender<NotificationResponse>,
    ) {
        let push = self.clone();
        let on_message = Closure::<dyn FnMut(_)>::new(move |event: web_sys::MessageEvent| {
            let field = |name: &str| js_sys::Reflect::get(&event.data(), &name.into()).ok();
            let text = |name: &str| field(name).and_then(|value| value.as_string());
            match text("caelum").as_deref() {
                // This tab gets the message itself, if the account is here.
                Some("pushed") => {
                    let here = text("account")
                        .is_some_and(|account| push.0.accounts.borrow().contains_key(&account));
                    let port = event.ports().get(0).dyn_into::<web_sys::MessagePort>();
                    if let (true, Ok(port)) = (here, port) {
                        let _ = port.post_message(&JsValue::TRUE);
                    }
                }
                Some("open") => {
                    if let Some(tag) = text("conversation") {
                        let action = action(text("action").as_deref());
                        let _ = actions.try_send((tag, action));
                    }
                }
                _ => {}
            }
        });
        self.0
            .workers
            .set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        on_message.forget();

        let push = self.clone();
        let Some(document) = window.document() else {
            return;
        };
        let shown = document.clone();
        let on_visible = Closure::<dyn FnMut()>::new(move || {
            if !shown.hidden() {
                for registration in push.registrations() {
                    spawn_local(close(registration, None));
                }
            }
        });
        let _ = document.add_event_listener_with_callback(
            "visibilitychange",
            on_visible.as_ref().unchecked_ref(),
        );
        on_visible.forget();
    }

    fn registrations(&self) -> Vec<ServiceWorkerRegistration> {
        let accounts = self.0.accounts.borrow();
        accounts
            .values()
            .filter_map(|a| a.registration.clone())
            .collect()
    }

    /// The registration that shows an account's notifications, if it runs.
    pub fn registration(&self, account: &str) -> Option<ServiceWorkerRegistration> {
        self.0.accounts.borrow().get(account)?.registration.clone()
    }

    fn register(&self, account: &str, on: bool) {
        if on {
            self.0
                .accounts
                .borrow_mut()
                .entry(account.to_owned())
                .or_default();
            self.set_up(account);
            return;
        }
        self.0.accounts.borrow_mut().remove(account);
        let (push, scope) = (self.clone(), scope(account));
        spawn_local(async move {
            if let Err(e) = push.remove(&scope).await {
                log::warn!("giving up push: {e:?}");
            }
        });
    }

    fn set_key(&self, account: &str, key: Option<&str>) {
        if let Some(account) = self.0.accounts.borrow_mut().get_mut(account) {
            account.key = Some(key.map(str::to_owned));
        }
        self.set_up(account);
    }

    /// The user said whether Caelum may notify.
    pub fn permission_changed(&self) {
        let accounts: Vec<String> = self.0.accounts.borrow().keys().cloned().collect();
        for account in accounts {
            self.set_up(&account);
        }
    }

    /// Subscribes an account, trying again while that fails, and hands its
    /// endpoint to its backend.
    fn set_up(&self, account: &str) {
        match web_sys::Notification::permission() {
            web_sys::NotificationPermission::Granted => {}
            // Asked at the first click; see notifications.rs.
            web_sys::NotificationPermission::Default => return,
            _ => {
                self.tell(account, None);
                return;
            }
        }
        let attempt = self.0.attempts.get() + 1;
        self.0.attempts.set(attempt);
        match self.0.accounts.borrow_mut().get_mut(account) {
            Some(account) => account.attempt = attempt,
            None => return,
        }
        let (push, account) = (self.clone(), account.to_owned());
        spawn_local(async move {
            let mut wait = RETRY;
            loop {
                let result = push.subscribe(&account).await;
                if !push.is_current(&account, attempt) {
                    return;
                }
                match result {
                    Ok(Some(endpoint)) => {
                        push.tell(&account, endpoint);
                        return;
                    }
                    // Its app server's key comes later.
                    Ok(None) => return,
                    Err(e) => log::warn!("setting up push: {e:?}"),
                }
                caelum_core::rt::time::sleep(wait).await;
                if !push.is_current(&account, attempt) {
                    return;
                }
                wait = (wait * 2).min(MAX_RETRY);
            }
        });
    }

    fn is_current(&self, account: &str, attempt: u64) -> bool {
        let accounts = self.0.accounts.borrow();
        accounts.get(account).is_some_and(|a| a.attempt == attempt)
    }

    fn tell(&self, account: &str, endpoint: Option<PushEndpoint>) {
        let _ = self.0.endpoints.try_send((account.to_owned(), endpoint));
    }

    /// The account's endpoint: `Some(None)` if its app server has no key to
    /// subscribe with, and `None` while that is not known.
    async fn subscribe(&self, account: &str) -> Result<Option<Option<PushEndpoint>>, JsValue> {
        let registration = self.start_worker(account).await?;
        if let Some(account) = self.0.accounts.borrow_mut().get_mut(account) {
            account.registration = Some(registration.clone());
        }
        // Caelum is open now: what it said while closed is out of date.
        close(registration.clone(), None).await;
        let (key, gateway) = if account.starts_with("mx-") {
            let Some(gateway) = matrix_gateway() else {
                return Ok(Some(None));
            };
            let key = fetch_key(&gateway).await?;
            (key, Some(format!("{gateway}/_matrix/push/v1/notify")))
        } else {
            let known = self.0.accounts.borrow().get(account).map(|a| a.key.clone());
            match known.flatten() {
                Some(Some(key)) => (key, None),
                Some(None) => return Ok(Some(None)),
                None => return Ok(None),
            }
        };
        let subscription = subscription(&registration, &key).await?;
        Ok(Some(Some(PushEndpoint {
            keys: Some(keys(&subscription)?),
            url: subscription.endpoint(),
            gateway,
        })))
    }

    /// The account's service worker, once it runs.
    async fn start_worker(&self, account: &str) -> Result<ServiceWorkerRegistration, JsValue> {
        let options = web_sys::RegistrationOptions::new();
        options.set_scope(&scope(account));
        let registration: ServiceWorkerRegistration =
            JsFuture::from(self.0.workers.register_with_options(WORKER, &options))
                .await?
                .dyn_into()?;
        // The browser looks for a newer script when someone visits the
        // scope, which has no pages.
        if registration.active().is_some()
            && let Ok(update) = registration.update()
        {
            spawn_local(async move {
                if let Err(e) = JsFuture::from(update).await {
                    log::info!("cannot look for a newer service worker: {e:?}");
                }
            });
        }
        for _ in 0..START_ATTEMPTS {
            if registration.active().is_some() {
                return Ok(registration);
            }
            caelum_core::rt::time::sleep(START_POLL).await;
        }
        Err("the service worker did not start".into())
    }

    /// Ends the subscription and the service worker at `scope`.
    async fn remove(&self, scope: &str) -> Result<(), JsValue> {
        let found =
            JsFuture::from(self.0.workers.get_registration_with_document_url(scope)).await?;
        let Ok(registration) = found.dyn_into::<ServiceWorkerRegistration>() else {
            return Ok(());
        };
        // A wider scope's, of something else served here.
        if !registration.scope().ends_with(scope) {
            return Ok(());
        }
        let current = JsFuture::from(registration.push_manager()?.get_subscription()?).await?;
        if let Ok(current) = current.dyn_into::<PushSubscription>() {
            JsFuture::from(current.unsubscribe()?).await?;
        }
        JsFuture::from(registration.unregister()?).await?;
        Ok(())
    }
}

/// Where an account's service worker is registered. Account IDs hold only
/// letters, digits and dashes.
fn scope(account: &str) -> String {
    format!("push/{account}/")
}

/// The Matrix push gateway's address, without a slash at its end. A page
/// that names none has no push for Matrix.
fn matrix_gateway() -> Option<String> {
    let meta = web_sys::window()?
        .document()?
        .query_selector(GATEWAY_META)
        .ok()??;
    let address = meta.get_attribute("content")?;
    let address = address.trim().trim_end_matches('/');
    (!address.is_empty()).then(|| address.to_owned())
}

/// The key the gateway signs its pushes with.
async fn fetch_key(gateway: &str) -> Result<String, JsValue> {
    let window = web_sys::window().ok_or("no browser window")?;
    let response: web_sys::Response =
        JsFuture::from(window.fetch_with_str(&format!("{gateway}/vapid")))
            .await?
            .dyn_into()?;
    if !response.ok() {
        return Err(format!("{gateway}/vapid answered {}", response.status()).into());
    }
    let answer = JsFuture::from(response.json()?).await?;
    js_sys::Reflect::get(&answer, &"vapid".into())?
        .as_string()
        .ok_or_else(|| format!("{gateway}/vapid names no key").into())
}

/// The registration's push subscription for `key`, made anew if it has
/// another key's.
async fn subscription(
    registration: &ServiceWorkerRegistration,
    key: &str,
) -> Result<PushSubscription, JsValue> {
    let manager = registration.push_manager()?;
    if let Ok(current) = JsFuture::from(manager.get_subscription()?)
        .await?
        .dyn_into::<PushSubscription>()
    {
        let of = current.options().application_server_key()?;
        if of.is_some_and(|of| base64url(&of) == key.trim_end_matches('=')) {
            return Ok(current);
        }
        JsFuture::from(current.unsubscribe()?).await?;
    }
    let options = web_sys::PushSubscriptionOptionsInit::new();
    options.set_user_visible_only(true);
    options.set_application_server_key_opt_str(Some(key));
    JsFuture::from(manager.subscribe_with_options(&options)?)
        .await?
        .dyn_into()
}

fn keys(subscription: &PushSubscription) -> Result<PushKeys, JsValue> {
    let key = |name| {
        let key = subscription.get_key(name)?;
        Ok::<_, JsValue>(base64url(&key.ok_or("the subscription has no keys")?))
    };
    Ok(PushKeys {
        p256dh: key(web_sys::PushEncryptionKeyName::P256dh)?,
        auth: key(web_sys::PushEncryptionKeyName::Auth)?,
    })
}

fn base64url(bytes: &js_sys::ArrayBuffer) -> String {
    use base64::Engine as _;
    let bytes = js_sys::Uint8Array::new(bytes).to_vec();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// Closes a registration's notification under `tag`, or with `None` the one
/// that says messages wait.
pub async fn close(registration: ServiceWorkerRegistration, tag: Option<String>) {
    let Ok(shown) = registration.get_notifications() else {
        return;
    };
    let Ok(shown) = JsFuture::from(shown).await else {
        return;
    };
    for notification in js_sys::Array::from(&shown).iter() {
        let Ok(notification) = notification.dyn_into::<web_sys::Notification>() else {
            continue;
        };
        let closes = match &tag {
            Some(tag) => notification.tag().as_ref() == Some(tag),
            None => js_sys::Reflect::get(&notification.data(), &"waiting".into())
                .is_ok_and(|waiting| waiting.is_truthy()),
        };
        if closes {
            notification.close();
        }
    }
}

/// What a press on a notification asks for, by its button.
fn action(button: Option<&str>) -> NotificationAction {
    match button {
        Some(ANSWER_ACTION) => NotificationAction::Answer,
        Some(DECLINE_ACTION) => NotificationAction::Decline,
        _ => NotificationAction::Open,
    }
}

/// The notification that opened this page, and what the user did with it,
/// which the service worker puts in the address.
pub fn opened_with() -> Option<NotificationResponse> {
    let window = web_sys::window()?;
    let location = window.location();
    let hash = location.hash().ok()?;
    let (button, conversation) = hash.strip_prefix('#')?.split_once('=')?;
    if !["open", ANSWER_ACTION].contains(&button) {
        return None;
    }
    let conversation = js_sys::decode_uri_component(conversation).ok()?;
    let search = location.search().unwrap_or_default();
    let address = format!("{}{search}", location.pathname().ok()?);
    // So that loading the page again does not open it again.
    let _ = window
        .history()
        .and_then(|h| h.replace_state_with_url(&JsValue::NULL, "", Some(&address)));
    Some((conversation.into(), action(Some(button))))
}
