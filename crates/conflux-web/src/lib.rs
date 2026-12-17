//! Conflux in the browser.
//!
//! `index.html` loads the WebAssembly module and calls [`run`], which loads
//! the fonts and the files kept in IndexedDB, then runs GPUI's web platform
//! on a canvas filling the page. The backends run in the page
//! too: Matrix keeps its stores in IndexedDB, and XMPP connects over
//! WebSocket or BOSH. What the UI needs from the platform (picking, saving
//! and opening files, notifications) goes through the browser's own APIs.
#![cfg(target_family = "wasm")]

mod files;
mod logging;
mod notifications;

use std::rc::Rc;

use conflux_core::Storage;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;

/// The fonts the page serves next to it, in `fonts/` (see
/// `scripts/build-web.sh`). GPUI's web platform draws text only in fonts it
/// was given; the browser's own fonts stand in for missing characters, such
/// as emoji.
const FONTS: [&str; 9] = [
    "Inter-Regular.ttf",
    "Inter-Italic.ttf",
    "Inter-Medium.ttf",
    "Inter-SemiBold.ttf",
    "Inter-Bold.ttf",
    "Inter-BoldItalic.ttf",
    // GPUI's default font fallback list includes Noto Sans.
    "NotoSans-Regular.ttf",
    "NotoSansMono-Regular.ttf",
    "NotoSansMono-Bold.ttf",
];

/// Loads the fonts and the kept files, and starts Conflux. `index.html`
/// calls this once the module is loaded, and shows the error if it fails.
#[wasm_bindgen]
pub async fn run() -> Result<(), JsValue> {
    logging::init();
    keep_storage();
    let fonts = load_fonts().await?;
    conflux_core::fs::load().await?;
    let root = Storage::default_root().ok_or("no data directory")?;
    let storage = Storage::new(&root, false).map_err(|e| format!("cannot open storage: {e:#}"))?;
    gpui_platform::single_threaded_web()
        .with_assets(conflux_ui::Assets)
        .run(move |cx| {
            if let Err(e) = cx.text_system().add_fonts(fonts) {
                log::error!("cannot load the fonts: {e:#}");
            }
            conflux_ui::init(cx);
            if reduced_motion() {
                cx.set_reduce_motion(true);
            }
            let hooks = hooks(storage.root());
            // The page is the window: the browser owns its size.
            if let Err(e) = conflux_ui::open_main_window(storage, hooks, true, cx) {
                log::error!("cannot open window: {e:#}");
            }
        });
    Ok(())
}

/// Asks the browser not to clear this site's storage, where the accounts,
/// keys and history are, when it runs short of space. Browsers grant it
/// to sites people use, or ask them.
fn keep_storage() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let Ok(request) = window.navigator().storage().persist() else {
        return;
    };
    wasm_bindgen_futures::spawn_local(async move {
        match wasm_bindgen_futures::JsFuture::from(request).await {
            Ok(granted) if granted.as_bool() == Some(true) => log::info!("storage is persistent"),
            _ => log::info!("the browser may clear this site's storage when space runs short"),
        }
    });
}

async fn load_fonts() -> Result<Vec<std::borrow::Cow<'static, [u8]>>, JsValue> {
    let window = web_sys::window().ok_or("no browser window")?;
    let fetches: Vec<_> = FONTS
        .iter()
        .map(|name| {
            let request = window.fetch_with_str(&format!("fonts/{name}"));
            async move {
                let response: web_sys::Response = wasm_bindgen_futures::JsFuture::from(request)
                    .await?
                    .dyn_into()?;
                if !response.ok() {
                    return Err(JsValue::from(format!(
                        "cannot load fonts/{name}: {} {}",
                        response.status(),
                        response.status_text()
                    )));
                }
                let buffer = wasm_bindgen_futures::JsFuture::from(response.array_buffer()?).await?;
                Ok(std::borrow::Cow::Owned(
                    js_sys::Uint8Array::new(&buffer).to_vec(),
                ))
            }
        })
        .collect();
    futures_util::future::try_join_all(fetches).await
}

fn hooks(root: &std::path::Path) -> conflux_ui::PlatformHooks {
    let (notifier, actions) = notifications::WebNotifier::start();
    conflux_ui::PlatformHooks {
        notifier: Some(Rc::new(notifier)),
        notification_actions: Some(actions),
        pick_file: Some(files::picker(root.join("media").join("uploads"))),
        save_download: Some(files::downloader()),
        open_file: Some(files::opener()),
        ..Default::default()
    }
}

/// Whether the user asked the system for less motion.
fn reduced_motion() -> bool {
    web_sys::window()
        .and_then(|w| {
            w.match_media("(prefers-reduced-motion: reduce)")
                .ok()
                .flatten()
        })
        .is_some_and(|query| query.matches())
}
