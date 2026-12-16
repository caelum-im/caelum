//! Message notifications through the browser's Notifications API.
//!
//! Browsers let a page ask to notify only while the user does something on
//! it, so permission is asked at the first click or key press. Clicking a
//! notification brings the tab forward and opens its conversation; the
//! browser offers no Reply or Mark as read buttons outside a service worker.

use std::cell::RefCell;
use std::collections::HashMap;

use conflux_core::Notification;
use conflux_ui::{NotificationAction, NotificationResponse, Notifier};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;

pub struct WebNotifier {
    shown: RefCell<HashMap<String, Shown>>,
    actions: async_channel::Sender<NotificationResponse>,
}

/// A notification on screen, with the handler that answers its click.
struct Shown {
    notification: web_sys::Notification,
    _on_click: Closure<dyn FnMut()>,
}

impl WebNotifier {
    /// The notifier, and what the user does with its notifications.
    pub fn start() -> (Self, async_channel::Receiver<NotificationResponse>) {
        ask_permission_on_first_gesture();
        let (actions, rx) = async_channel::unbounded();
        let notifier = Self {
            shown: RefCell::default(),
            actions,
        };
        (notifier, rx)
    }
}

fn granted() -> bool {
    web_sys::Notification::permission() == web_sys::NotificationPermission::Granted
}

/// Asks for permission to notify when the user first clicks or types on
/// the page, if the browser has not been told yet.
fn ask_permission_on_first_gesture() {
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
        if asked.replace(true) {
            return;
        }
        match web_sys::Notification::request_permission() {
            Ok(promise) => drop(wasm_bindgen_futures::JsFuture::from(promise)),
            Err(e) => log::warn!("cannot ask to notify: {e:?}"),
        }
    });
    for event in ["pointerdown", "keydown"] {
        let _ = window.add_event_listener_with_callback(event, ask.as_ref().unchecked_ref());
    }
    // It listens as long as the page lives.
    ask.forget();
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
    }
}
