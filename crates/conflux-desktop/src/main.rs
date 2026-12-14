//! Conflux for Linux and Windows.

// No console window for release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::Context as _;
use conflux_core::Storage;

mod audio;
#[cfg(target_os = "linux")]
mod notifications;

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(
        "warn,tracing::span=error,conflux_core=info,conflux_matrix=info,conflux_xmpp=info,conflux_ui=info",
    ))
    .init();

    let root = Storage::default_root().context("no data directory for this user")?;
    let storage = Storage::new(&root, true)?;
    log::info!("data directory: {}", root.display());

    gpui_platform::application()
        .with_assets(conflux_ui::Assets)
        .run(move |cx| {
            conflux_ui::init(cx);
            follow_reduced_motion(cx);
            if let Err(e) = conflux_ui::open_main_window(storage, hooks(), false, cx) {
                log::error!("cannot open window: {e:#}");
                cx.quit();
            }
        });
    Ok(())
}

/// Linux shows notifications through its own D-Bus notifier; Windows
/// through GPUI's toasts, which the UI sets up when no notifier is given.
fn hooks() -> conflux_ui::PlatformHooks {
    #[allow(unused_mut)]
    let mut hooks = conflux_ui::PlatformHooks {
        audio: Some(std::rc::Rc::new(audio::DesktopAudio::new())),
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

/// Keeps animations still when the desktop turns them off: GNOME's
/// `enable-animations`, which other desktops built on GTK follow too.
fn follow_reduced_motion(cx: &mut gpui::App) {
    if !cfg!(any(target_os = "linux", target_os = "freebsd")) {
        return;
    }
    let asked = cx.background_executor().spawn(async {
        std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "enable-animations"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .is_some_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "false")
    });
    cx.spawn(async move |cx| {
        if asked.await {
            log::info!("the desktop turned animations off");
            cx.update(|cx| cx.set_reduce_motion(true));
        }
    })
    .detach();
}
