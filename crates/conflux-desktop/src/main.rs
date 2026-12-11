//! Conflux for Linux and Windows.

// No console window for release builds on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::Context as _;
use conflux_core::Storage;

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
            if let Err(e) = conflux_ui::open_main_window(
                storage,
                conflux_ui::PlatformHooks::default(),
                false,
                cx,
            ) {
                log::error!("cannot open window: {e:#}");
                cx.quit();
            }
        });
    Ok(())
}
