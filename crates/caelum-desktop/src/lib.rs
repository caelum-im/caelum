// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The apps on Linux, macOS and Windows. Their programs, in `apps/`, say
//! which app they are and call [`main`].

use anyhow::Context as _;
use caelum_core::{Storage, app};

mod audio;
mod calls;
mod camera;
mod instance;
#[cfg(target_os = "macos")]
mod notification_center;
#[cfg(target_os = "linux")]
mod notifications;
#[cfg(any(windows, target_os = "macos", test))]
mod pictures;
mod running;
#[cfg(any(windows, test))]
mod toast_xml;
#[cfg(windows)]
mod toasts;
mod tray;
mod video;

/// Runs the app, until the user quits.
pub fn main() -> anyhow::Result<()> {
    if caelum_video::helped() {
        return Ok(());
    }
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        "warn,tracing::span=error,caelum_core=info,caelum_matrix=info,caelum_xmpp=info,caelum_ui=info,caelum_call=info",
    ))
    .init();

    let root = Storage::default_root().context("no data directory for this user")?;
    let storage = Storage::new(&root, true)?;
    log::info!("data directory: {}", root.display());
    let guard = match instance::claim(&root) {
        instance::Instance::First(guard) => guard,
        instance::Instance::Running => {
            log::info!("already running on this data directory; showing its window");
            return Ok(());
        }
    };

    let shown = guard.shown.clone();
    let hidden = std::env::args().any(|arg| arg == running::HIDDEN);
    let app = gpui_platform::application().with_assets(caelum_ui::Assets);
    // A click on the Dock's icon.
    app.on_reopen(show);
    app.run(move |cx| {
        caelum_ui::init(cx);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.bind_keys([gpui::KeyBinding::new("ctrl-q", Quit, None)]);
        if cfg!(target_os = "macos") {
            macos_menu(cx);
        }
        follow_reduced_motion(cx);
        let (chosen_tx, chosen) = async_channel::unbounded();
        let tray = std::rc::Rc::new(tray::Tray::new(chosen_tx));
        let running = running::hooks(&root, tray);
        let hidden = hidden && (running.state)().after_close;
        let hooks = hooks(running);
        if hidden {
            caelum_ui::prepare_main_window(storage, hooks, false, cx);
        } else {
            let window = caelum_ui::open_main_window(storage, hooks, false, cx);
            cx.spawn(async move |cx| {
                if let Err(e) = window.await {
                    log::error!("cannot open window: {e:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        }
        cx.spawn(async move |cx| {
            while let Ok(chosen) = chosen.recv().await {
                cx.update(|cx| match chosen {
                    tray::Chosen::Open => show(cx),
                    tray::Chosen::Quit => cx.quit(),
                });
            }
        })
        .detach();
        // A later launch shows this window instead of running twice.
        cx.spawn(async move |cx| {
            while shown.recv().await.is_ok() {
                cx.update(show);
            }
        })
        .detach();
    });
    drop(guard);
    Ok(())
}

/// Brings the window to the front, or opens it again.
fn show(cx: &mut gpui::App) {
    let shown = caelum_ui::show_main_window(cx);
    cx.spawn(async move |_| {
        if let Err(e) = shown.await {
            log::error!("cannot open window: {e:#}");
        }
    })
    .detach();
}

gpui::actions!(caelum, [Hide, CloseWindow, Quit]);

fn macos_menu(cx: &mut gpui::App) {
    use gpui::{KeyBinding, Menu, MenuItem};

    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(window) = cx.active_window() {
            // Not in the middle of the window's own handling of the key.
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, _| window.remove_window());
            });
        }
    });
    cx.bind_keys([
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
    ]);
    let name = app().name;
    cx.set_menus([Menu::new(name).items([
        MenuItem::action(format!("Hide {name}"), Hide),
        MenuItem::action("Close Window", CloseWindow),
        MenuItem::Separator,
        MenuItem::action(format!("Quit {name}"), Quit),
    ])]);
}

/// Notifications go over D-Bus on Linux and as toasts on Windows, and
/// through the Notification Center on macOS.
fn hooks(running: caelum_ui::RunningHooks) -> caelum_ui::PlatformHooks {
    let audio = std::rc::Rc::new(caelum_audio::Audio::new());
    #[allow(unused_mut)]
    let mut hooks = caelum_ui::PlatformHooks {
        audio: Some(std::rc::Rc::new(audio::DesktopAudio(audio.clone()))),
        video: Some(std::rc::Rc::new(video::DesktopVideo(audio))),
        qr_scanner: Some(camera::scanner()),
        calls: Some(std::rc::Rc::new(calls::DesktopCalls::default())),
        running: Some(running),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    {
        let (notifier, actions) = notifications::LinuxNotifier::start();
        hooks.notifier = Some(notifier);
        hooks.notification_actions = Some(actions);
    }
    #[cfg(windows)]
    {
        let (notifier, actions) = toasts::WindowsNotifier::start();
        hooks.notifier = Some(notifier);
        hooks.notification_actions = Some(actions);
    }
    #[cfg(target_os = "macos")]
    if let Some((notifier, actions)) = notification_center::MacNotifier::start() {
        hooks.notifier = Some(notifier);
        hooks.notification_actions = Some(actions);
    }
    hooks
}

/// Read the desktop's reduced-motion preference once at startup.
fn follow_reduced_motion(cx: &mut gpui::App) {
    let (program, args, enabled) = match std::env::consts::OS {
        "linux" | "freebsd" => (
            "gsettings",
            ["get", "org.gnome.desktop.interface", "enable-animations"],
            "false",
        ),
        "macos" => (
            "/usr/bin/defaults",
            ["read", "com.apple.universalaccess", "reduceMotion"],
            "1",
        ),
        _ => return,
    };
    let asked = cx.background_executor().spawn(async move {
        std::process::Command::new(program)
            .args(args)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .is_some_and(|out| String::from_utf8_lossy(&out.stdout).trim() == enabled)
    });
    cx.spawn(async move |cx| {
        if asked.await {
            log::info!("the desktop turned animations off");
            cx.update(|cx| cx.set_reduce_motion(true));
        }
    })
    .detach();
}
