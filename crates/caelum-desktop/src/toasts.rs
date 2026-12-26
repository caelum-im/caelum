// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Windows toasts, one per conversation. GPUI's are always silent; these
//! come with the system's sound for messages where the notification has one,
//! and Windows leaves it out when the user does not want to be disturbed.
//!
//! They come and go on a thread of their own: showing one is a COM call to
//! another process, during which the main thread would handle window
//! messages in the middle of an update.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use async_channel::{Receiver, Sender};
use caelum_core::{Notification, app};
use caelum_ui::{
    ANSWER_ACTION, DECLINE_ACTION, MARK_READ_ACTION, NotificationAction, NotificationResponse,
    Notifier, REPLY_ACTION,
};
use gpui::App;
use windows::Data::Xml::Dom::XmlDocument;
use windows::Foundation::TypedEventHandler;
use windows::UI::Notifications::{
    ToastActivatedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::{HSTRING, IInspectable, Interface as _};

use crate::pictures::{self, Pictures};
use crate::toast_xml::{Toast, file_url};

enum Command {
    Show {
        tag: String,
        toast: Toast,
        /// The sender's picture, as PNG.
        picture: Option<Arc<Vec<u8>>>,
    },
    Dismiss(String),
}

/// A toast on the screen or in the notification center.
struct Shown {
    toast: ToastNotification,
    /// The file of its picture, which Windows reads whenever it shows it.
    picture: Option<PathBuf>,
}

impl Shown {
    fn hide(self, notifier: &ToastNotifier) -> windows::core::Result<()> {
        let hidden = notifier.Hide(&self.toast);
        if let Some(picture) = &self.picture {
            pictures::remove(picture);
        }
        hidden
    }
}

pub struct WindowsNotifier {
    commands: Sender<Command>,
}

impl WindowsNotifier {
    /// Starts the notifier; what the user does with notifications arrives
    /// on the receiver.
    pub fn start() -> (Rc<dyn Notifier>, Receiver<NotificationResponse>) {
        let (commands, commands_rx) = async_channel::unbounded();
        let (actions_tx, actions) = async_channel::unbounded();
        let spawned = std::thread::Builder::new()
            .name("notifications".into())
            .spawn(move || {
                if let Err(e) = serve(&commands_rx, &actions_tx) {
                    log::warn!("no notifications: {e}");
                }
            });
        if let Err(e) = spawned {
            log::warn!("no notifications: {e}");
        }
        (Rc::new(Self { commands }), actions)
    }
}

impl Notifier for WindowsNotifier {
    fn show(&self, tag: &str, notification: &Notification, _: &mut App) {
        self.commands
            .try_send(Command::Show {
                tag: tag.to_owned(),
                toast: Toast {
                    title: notification.title.clone(),
                    body: notification.body(),
                    actionable: notification.actionable,
                    call: notification.call,
                    sound: notification.sound,
                    // Once it is in a file.
                    picture: None,
                },
                picture: notification.picture.clone(),
            })
            .ok();
    }

    fn dismiss(&self, tag: &str, _: &mut App) {
        self.commands
            .try_send(Command::Dismiss(tag.to_owned()))
            .ok();
    }
}

fn serve(
    commands: &Receiver<Command>,
    actions: &Sender<NotificationResponse>,
) -> windows::core::Result<()> {
    // SAFETY: this thread is ours, and nothing set up COM on it before.
    unsafe { RoInitialize(RO_INIT_MULTITHREADED)? };
    // Toasts of a program without a shortcut show under this name.
    windows_registry::CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{}", app().id))
        .and_then(|key| key.set_string("DisplayName", app().name))
        .inspect_err(|e| log::warn!("naming the notifications: {e}"))
        .ok();
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app().id))?;
    let mut shown: HashMap<String, Shown> = HashMap::new();
    let mut pictures = Pictures::start();
    while let Ok(command) = commands.recv_blocking() {
        match command {
            Command::Show {
                tag,
                mut toast,
                picture,
            } => {
                if let Some(before) = shown.remove(&tag) {
                    before.hide(&notifier).ok();
                }
                let picture = picture.and_then(|png| pictures.write(&png));
                toast.picture = picture.as_deref().and_then(file_url);
                match show(&notifier, &tag, &toast, actions) {
                    Ok(toast) => {
                        shown.insert(tag, Shown { toast, picture });
                    }
                    Err(e) => {
                        log::warn!("showing a notification: {e}");
                        if let Some(picture) = &picture {
                            pictures::remove(picture);
                        }
                    }
                }
            }
            Command::Dismiss(tag) => {
                if let Some(toast) = shown.remove(&tag)
                    && let Err(e) = toast.hide(&notifier)
                {
                    log::debug!("closing a notification: {e}");
                }
            }
        }
    }
    Ok(())
}

fn show(
    notifier: &ToastNotifier,
    tag: &str,
    toast: &Toast,
    actions: &Sender<NotificationResponse>,
) -> windows::core::Result<ToastNotification> {
    let document = XmlDocument::new()?;
    document.LoadXml(&HSTRING::from(toast.xml()))?;
    let shown = ToastNotification::CreateToastNotification(&document)?;
    let (tag, actions) = (tag.to_owned(), actions.clone());
    shown.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
        move |_, arguments| {
            let pressed = arguments
                .as_ref()
                .and_then(|a| a.cast::<ToastActivatedEventArgs>().ok())
                .and_then(|a| a.Arguments().ok())
                .map(|a| a.to_string())
                .unwrap_or_default();
            let action = match pressed.as_str() {
                MARK_READ_ACTION => NotificationAction::MarkRead,
                REPLY_ACTION => NotificationAction::Compose,
                ANSWER_ACTION => NotificationAction::Answer,
                DECLINE_ACTION => NotificationAction::Decline,
                _ => NotificationAction::Open,
            };
            actions.try_send((tag.clone(), action)).ok();
            Ok(())
        },
    ))?;
    notifier.Show(&shown)?;
    Ok(shown)
}
