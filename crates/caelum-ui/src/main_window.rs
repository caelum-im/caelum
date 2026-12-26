// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The main window. On the desktop it may close and come back while the
//! accounts go on without it (see [`PlatformHooks::running`]): the chat state
//! lives here, and each window shows it anew.

use std::rc::Rc;
use std::sync::Arc;

use caelum_core::{Notification, Storage, notification_tag, parse_notification_tag};
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Entity, Global, QuitMode,
    Subscription, Task, TaskExt as _, WindowBounds, WindowOptions, px, size,
};

use crate::state::ChatEvent;
use crate::{
    ANSWER_ACTION, CaelumApp, ChatState, DECLINE_ACTION, GpuiNotifier, MARK_READ_ACTION,
    NotificationAction, PlatformHooks, REPLY_ACTION, app_name, keys, zoom,
};

/// The tag of the notification that Caelum runs on. It names no conversation.
const RUNS_ON_TAG: &str = "runs-on";

struct MainWindow {
    chat: Entity<ChatState>,
    hooks: PlatformHooks,
    fullscreen: bool,
    shown: Shown,
}

impl Global for MainWindow {}

enum Shown {
    /// There is no window; this follows the notifications meanwhile.
    No {
        _meanwhile: Option<Unattended>,
    },
    Opening,
    Yes(AnyWindowHandle),
}

struct Unattended {
    _events: Subscription,
    _actions: Option<Task<()>>,
}

/// The window's own icon, which X11 shows when no desktop entry matches the
/// window's class. Wayland has none: compositors find the icon through the
/// desktop entry named after the app id (`scripts/install-linux.sh`).
fn window_icon() -> Option<Arc<image::RgbaImage>> {
    let [.., png] = caelum_core::app().icons;
    image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .inspect_err(|e| log::warn!("cannot decode the window icon: {e}"))
        .ok()
        .map(|icon| Arc::new(icon.into_rgba8()))
}

/// Opens the main window. `fullscreen` is for phones, where the system owns
/// the window size. GPUI opens windows on a later tick: the task finishes
/// once the window is open.
pub fn open_main_window(
    storage: Storage,
    hooks: PlatformHooks,
    fullscreen: bool,
    cx: &mut App,
) -> Task<anyhow::Result<()>> {
    start(storage, hooks, fullscreen, cx);
    show_main_window(cx)
}

/// Starts the accounts without a window, which [`show_main_window`] opens.
pub fn prepare_main_window(storage: Storage, hooks: PlatformHooks, fullscreen: bool, cx: &mut App) {
    start(storage, hooks, fullscreen, cx);
    let chat = cx.global::<MainWindow>().chat.clone();
    // Nobody sees the messages.
    chat.update(cx, |chat, cx| chat.set_window_active(false, cx));
}

fn start(storage: Storage, mut hooks: PlatformHooks, fullscreen: bool, cx: &mut App) {
    cx.set_app_identity(caelum_core::app().id, app_name());
    if hooks.notifier.is_none() {
        hooks.notifier = Some(Rc::new(GpuiNotifier));
        let (actions_tx, actions) = async_channel::unbounded();
        cx.on_system_notification_response(move |response, _| {
            let action = match response.action_id.as_deref() {
                Some(MARK_READ_ACTION) => NotificationAction::MarkRead,
                Some(REPLY_ACTION) => NotificationAction::Compose,
                Some(ANSWER_ACTION) => NotificationAction::Answer,
                Some(DECLINE_ACTION) => NotificationAction::Decline,
                _ => NotificationAction::Open,
            };
            actions_tx.try_send((response.tag.to_string(), action)).ok();
        });
        hooks.notification_actions = Some(actions);
    }
    let camera = hooks.qr_scanner.as_ref().map(|s| s.is_there.clone());
    let can_scan_qr = matches!(camera, Some(None));
    let follow = hooks.follow_location.clone();
    let chat = cx.new(|cx| ChatState::on_device(storage, can_scan_qr, follow, cx));
    let calls = hooks.calls.clone();
    chat.update(cx, |chat, _| chat.set_call_device(calls));
    if let Some(Some(check)) = camera {
        chat.update(cx, |chat, cx| chat.follow_camera(check, cx));
    }
    zoom::handle_actions(chat.downgrade(), cx);
    keys::install(cx);
    let shutdown_chat = chat.clone();
    let quit_hooks = hooks.clone();
    // GPUI waits up to its SHUTDOWN_TIMEOUT (200 ms) for this.
    cx.on_app_quit(move |cx| {
        // Notifications would outlive the app that opens their chats,
        // unless its accounts go on in the background.
        let stays = quit_hooks.stays_connected();
        let notified = shutdown_chat.update(cx, |chat, _| chat.take_notified());
        if let Some(notifier) = &quit_hooks.notifier
            && !stays
        {
            for (account, conversation, thread) in notified {
                notifier.dismiss(
                    &notification_tag(&account, &conversation, thread.as_deref()),
                    cx,
                );
            }
            if quit_hooks.running.is_some() {
                notifier.dismiss(RUNS_ON_TAG, cx);
            }
        }
        if !stays {
            quit_hooks.keep_alive(false);
        }
        shutdown_chat.update(cx, |chat, _| chat.shutdown())
    })
    .detach();
    if hooks.running.is_some() {
        set_quit_mode(hooks.runs_on(), cx);
    }
    cx.set_global(MainWindow {
        chat,
        hooks,
        fullscreen,
        shown: Shown::No { _meanwhile: None },
    });
    cx.on_window_closed(window_closed).detach();
    attend_without_window(cx);
}

/// Shows the main window: brings it to the front, or opens it again.
pub fn show_main_window(cx: &mut App) -> Task<anyhow::Result<()>> {
    let Some(main) = cx.try_global::<MainWindow>() else {
        return Task::ready(Ok(()));
    };
    match main.shown {
        Shown::Yes(window) => {
            cx.activate(true);
            return Task::ready(window.update(cx, |_, window, _| window.activate_window()));
        }
        Shown::Opening => return Task::ready(Ok(())),
        Shown::No { .. } => {}
    }
    let (chat, hooks, fullscreen) = (main.chat.clone(), main.hooks.clone(), main.fullscreen);
    if let Some(notifier) = hooks.notifier.clone().filter(|_| hooks.running.is_some()) {
        notifier.dismiss(RUNS_ON_TAG, cx);
    }
    let options = if fullscreen {
        WindowOptions {
            window_bounds: None,
            ..Default::default()
        }
    } else {
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1100.), px(720.)),
                cx,
            ))),
            window_min_size: Some(size(px(360.), px(480.))),
            app_id: Some(caelum_core::app().id.into()),
            icon: window_icon(),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some(app_name().into()),
                ..Default::default()
            }),
            ..Default::default()
        }
    };
    cx.global_mut::<MainWindow>().shown = Shown::Opening;
    // Everything in the window, overlays included, inherits the root's font.
    let font = gpui_base::Theme::global(cx).tokens.typography.sans.clone();
    let window = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| CaelumApp::new(chat, hooks, window, cx));
        cx.new(|cx| gpui::Styled::font_family(gpui_base::Root::new(view, window, cx), font))
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let window = window.await;
        cx.update(|cx| match window {
            Ok(window) => {
                cx.global_mut::<MainWindow>().shown = Shown::Yes(window.into());
                cx.activate(true);
                Ok(())
            }
            Err(e) => {
                attend_without_window(cx);
                Err(e)
            }
        })
    })
}

#[cfg(test)]
pub(crate) fn chat(cx: &App) -> Entity<ChatState> {
    cx.global::<MainWindow>().chat.clone()
}

/// Whether Caelum goes on once its window closes, from now on.
pub(crate) fn set_runs_on(on: bool, cx: &mut App) {
    set_quit_mode(on, cx);
}

fn set_quit_mode(runs_on: bool, cx: &mut App) {
    cx.set_quit_mode(match runs_on {
        true => QuitMode::Explicit,
        false => QuitMode::LastWindowClosed,
    });
}

fn window_closed(cx: &mut App, closed: gpui::WindowId) {
    let Some(main) = cx.try_global::<MainWindow>() else {
        return;
    };
    if !matches!(main.shown, Shown::Yes(window) if window.window_id() == closed) {
        return;
    }
    let hooks = main.hooks.clone();
    attend_without_window(cx);
    if let Some(running) = hooks.running.as_ref().filter(|r| (r.state)().after_close)
        && (running.closed)()
        && let Some(notifier) = &hooks.notifier
    {
        let mut told = Notification::new(
            caelum_core::ConversationId(String::new()),
            format!("{} is still running", app_name()),
            None,
            match (running.state)().icon {
                true => {
                    "Messages keep arriving. Its icon opens the window again, and quits. The \
                     account settings change this."
                }
                false => {
                    "Messages keep arriving. Start it again to open its window. The account \
                     menu quits, and the account settings change this."
                }
            },
            false,
        );
        told.actionable = false;
        told.sound = false;
        notifier.show(RUNS_ON_TAG, &told, cx);
    }
}

/// Does what the window's view does with notifications, while there is none.
fn attend_without_window(cx: &mut App) {
    let main = cx.global::<MainWindow>();
    let (chat, hooks) = (main.chat.clone(), main.hooks.clone());
    let actions = hooks.notification_actions.clone();
    let events = cx.subscribe(&chat, move |_, event: &ChatEvent, cx| {
        hooks.follow_notifications(event, cx)
    });
    let actions = actions.map(|actions| {
        cx.spawn(async move |cx: &mut AsyncApp| {
            while let Ok((tag, action)) = actions.recv().await {
                cx.update(|cx| notification_action(&chat, &tag, action, cx));
            }
        })
    });
    cx.global_mut::<MainWindow>().shown = Shown::No {
        _meanwhile: Some(Unattended {
            _events: events,
            _actions: actions,
        }),
    };
}

fn notification_action(
    chat: &Entity<ChatState>,
    tag: &str,
    action: NotificationAction,
    cx: &mut App,
) {
    let place = parse_notification_tag(tag);
    let opens = match (place, action) {
        (None, _) => true,
        (Some((account, conversation, thread)), action) => chat.update(cx, |chat, cx| {
            match action {
                NotificationAction::Open | NotificationAction::Compose => {
                    chat.notification_opened(account, conversation, thread, cx);
                    return true;
                }
                NotificationAction::Answer => {
                    chat.notification_answered(account, conversation, thread, cx);
                    return true;
                }
                NotificationAction::Take => chat.notification_taken(thread, cx),
                NotificationAction::Mute(muted) => chat.notification_muted(thread, muted, cx),
                NotificationAction::Decline => chat.notification_declined(thread, cx),
                NotificationAction::MarkRead => {
                    chat.notification_mark_read(account, conversation, thread, cx)
                }
                NotificationAction::Reply(body) => {
                    chat.notification_reply(account, conversation, thread, body, cx)
                }
            }
            false
        }),
    };
    if opens {
        // Later: this runs in a task that opening the window ends.
        cx.defer(|cx| {
            let shown = show_main_window(cx);
            shown.detach_and_log_err(cx)
        });
    }
}
