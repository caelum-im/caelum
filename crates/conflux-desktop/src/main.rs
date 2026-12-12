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
        let (notifier, opened) = notifications::LinuxNotifier::start();
        hooks.notifier = Some(notifier);
        hooks.notification_opened = Some(opened);
    }
    hooks
}
