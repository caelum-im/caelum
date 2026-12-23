//! Anemo for Linux, macOS and Windows.

// No console window for release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anemo_core::Storage;
use anyhow::Context as _;

mod audio;
mod camera;
mod instance;
#[cfg(target_os = "linux")]
mod notifications;
mod video;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        "warn,tracing::span=error,anemo_core=info,anemo_matrix=info,anemo_xmpp=info,anemo_ui=info",
    ))
    .init();

    let root = Storage::default_root().context("no data directory for this user")?;
    let storage = Storage::new(&root, true)?;
    log::info!("data directory: {}", root.display());
    let guard = match instance::claim(&root) {
        instance::Instance::First(guard) => guard,
        instance::Instance::Running => {
            log::info!("Anemo already runs on this data directory; showing its window");
            return Ok(());
        }
    };

    let shown = guard.shown.clone();
    gpui_platform::application()
        .with_quit_mode(gpui::QuitMode::LastWindowClosed)
        .with_assets(anemo_ui::Assets)
        .run(move |cx| {
            anemo_ui::init(cx);
            if cfg!(target_os = "macos") {
                macos_menu(cx);
            }
            follow_reduced_motion(cx);
            let window = anemo_ui::open_main_window(storage, hooks(), false, cx);
            cx.spawn(async move |cx| {
                if let Err(e) = window.await {
                    log::error!("cannot open window: {e:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            // A later launch shows this window instead of running twice.
            cx.spawn(async move |cx| {
                while shown.recv().await.is_ok() {
                    cx.update(|cx| {
                        for window in cx.windows() {
                            let _ = window.update(cx, |_, window, _| window.activate_window());
                        }
                        cx.activate(true);
                    });
                }
            })
            .detach();
        });
    drop(guard);
    Ok(())
}

gpui::actions!(anemo, [Hide, Quit]);

fn macos_menu(cx: &mut gpui::App) {
    use gpui::{KeyBinding, Menu, MenuItem};

    cx.on_action(|_: &Hide, cx| cx.hide());
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.bind_keys([
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("cmd-q", Quit, None),
        // Closing the sole window also ends the session.
        KeyBinding::new("cmd-w", Quit, None),
    ]);
    cx.set_menus([Menu::new("Anemo").items([
        MenuItem::action("Hide Anemo", Hide),
        MenuItem::Separator,
        MenuItem::action("Quit Anemo", Quit),
    ])]);
}

/// Linux uses D-Bus. The UI uses GPUI notifications on Windows and macOS.
fn hooks() -> anemo_ui::PlatformHooks {
    let audio = std::rc::Rc::new(anemo_audio::Audio::new());
    #[allow(unused_mut)]
    let mut hooks = anemo_ui::PlatformHooks {
        audio: Some(std::rc::Rc::new(audio::DesktopAudio(audio.clone()))),
        video: Some(std::rc::Rc::new(video::DesktopVideo(audio))),
        qr_scanner: camera::scanner(),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    {
        let (notifier, actions) = notifications::LinuxNotifier::start();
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
