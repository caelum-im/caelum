// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Message notifications through the browser's Notifications API.
//!
//! Browsers let a page ask to notify only while the user does something on
//! it, so permission is asked at the first click or key press. Clicking a
//! notification brings the tab forward and opens its conversation. An
//! account's service worker shows them where it has one (push.rs), as on
//! phones the page itself may not.

use std::cell::RefCell;
use std::collections::HashMap;

use caelum_core::Notification;
use caelum_ui::{
    ANSWER_ACTION, DECLINE_ACTION, NotificationAction, NotificationResponse, Notifier,
};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;

use crate::push::{self, WebPush};

pub struct WebNotifier {
    push: Option<WebPush>,
    shown: RefCell<HashMap<String, Shown>>,
    actions: async_channel::Sender<NotificationResponse>,
}

/// A notification on screen, with the handler that answers its click.
struct Shown {
    notification: web_sys::Notification,
    _on_click: Closure<dyn FnMut()>,
}

impl WebNotifier {
    /// The notifier, which tells `actions` what the user does with its
    /// notifications.
    pub fn start(
        push: Option<WebPush>,
        actions: async_channel::Sender<NotificationResponse>,
    ) -> Self {
        ask_permission_on_first_gesture(push.clone());
        Self {
            push,
            shown: RefCell::default(),
            actions,
        }
    }

    /// The service worker that shows the notifications under `tag`.
    fn worker(&self, tag: &str) -> Option<web_sys::ServiceWorkerRegistration> {
        let (account, _) = tag.split_once('\n')?;
        self.push.as_ref()?.registration(account)
    }
}

fn granted() -> bool {
    web_sys::Notification::permission() == web_sys::NotificationPermission::Granted
}

/// Asks for permission to notify when the user first clicks or types on
/// the page, if the browser has not been told yet. `push` waits for it.
fn ask_permission_on_first_gesture(push: Option<WebPush>) {
    if !notifications_supported()
        || web_sys::Notification::permission() != web_sys::NotificationPermission::Default
    {
        return;
    }
    let Some(window) = web_sys::window() else {
        return;
    };
    let asked = std::cell::Cell::new(false);
    let ask = Closure::<dyn FnMut()>::new(move || {
        // A touch counts as a gesture only once the finger is up, and a
        // browser refuses, for good, to ask before one.
        if asked.get() || !in_gesture() {
            return;
        }
        asked.set(true);
        match web_sys::Notification::request_permission() {
            Ok(promise) => {
                let push = push.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let answered = wasm_bindgen_futures::JsFuture::from(promise).await;
                    if let (Ok(_), Some(push)) = (answered, push) {
                        push.permission_changed();
                    }
                });
            }
            Err(e) => log::warn!("cannot ask to notify: {e:?}"),
        }
    });
    for event in ["pointerdown", "pointerup", "touchend", "click", "keydown"] {
        let _ = window.add_event_listener_with_callback(event, ask.as_ref().unchecked_ref());
    }
    // It listens as long as the page lives.
    ask.forget();
}

/// Whether the browser lets the page ask for something now, or does not say.
fn in_gesture() -> bool {
    let get = |of: &JsValue, name: &str| js_sys::Reflect::get(of, &name.into()).ok();
    web_sys::window()
        .and_then(|w| get(&w.navigator(), "userActivation"))
        .and_then(|activation| get(&activation, "isActive")?.as_bool())
        .unwrap_or(true)
}

/// Some browsers, such as Safari on iPhone outside a home screen app,
/// have no notifications at all.
fn notifications_supported() -> bool {
    web_sys::window()
        .is_some_and(|w| js_sys::Reflect::has(&w, &"Notification".into()).unwrap_or(false))
}

impl Notifier for WebNotifier {
    fn show(&self, tag: &str, notification: &Notification, _cx: &mut gpui::App) {
        if !notifications_supported() || !granted() {
            return;
        }
        let options = web_sys::NotificationOptions::new();
        options.set_body(&notification.body());
        options.set_tag(tag);
        if !notification.sound {
            options.set_silent(Some(true));
        }
        if let Some(picture) = notification.picture_url() {
            options.set_icon(&picture);
        }
        if notification.call {
            // It stays until it is answered.
            options.set_require_interaction(true);
        }
        if let Some(worker) = self.worker(tag) {
            if notification.call {
                let buttons = [(ANSWER_ACTION, "Answer"), (DECLINE_ACTION, "Decline")];
                let buttons =
                    buttons.map(|(id, title)| web_sys::NotificationAction::new(id, title));
                options.set_actions(&buttons.iter().collect::<js_sys::Array>());
            }
            match worker.show_notification_with_options(&notification.title, &options) {
                Ok(shown) => wasm_bindgen_futures::spawn_local(async move {
                    if let Err(e) = wasm_bindgen_futures::JsFuture::from(shown).await {
                        log::warn!("cannot notify: {e:?}");
                    }
                    // This says more than that a message waits.
                    push::close(worker, None).await;
                }),
                Err(e) => log::warn!("cannot notify: {e:?}"),
            }
            return;
        }
        let shown = match web_sys::Notification::new_with_options(&notification.title, &options) {
            Ok(shown) => shown,
            Err(e) => {
                log::warn!("cannot notify: {e:?}");
                return;
            }
        };
        let actions = self.actions.clone();
        let clicked_tag = tag.to_owned();
        let clicked = shown.clone();
        let on_click = Closure::<dyn FnMut()>::new(move || {
            if let Some(window) = web_sys::window() {
                let _ = window.focus();
            }
            clicked.close();
            let _ = actions.try_send((clicked_tag.clone(), NotificationAction::Open));
        });
        shown.set_onclick(Some(on_click.as_ref().unchecked_ref()));
        let previous = self.shown.borrow_mut().insert(
            tag.to_owned(),
            Shown {
                notification: shown,
                _on_click: on_click,
            },
        );
        if let Some(previous) = previous {
            previous.notification.set_onclick(None);
        }
    }

    fn dismiss(&self, tag: &str, _cx: &mut gpui::App) {
        if let Some(shown) = self.shown.borrow_mut().remove(tag) {
            shown.notification.set_onclick(None);
            shown.notification.close();
        }
        if let Some(worker) = self.worker(tag) {
            wasm_bindgen_futures::spawn_local(push::close(worker, Some(tag.to_owned())));
        }
    }
}
