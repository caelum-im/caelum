// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The apps in the browser.
//!
//! `index.html` loads the WebAssembly module and calls [`load`], which
//! reads the files kept in IndexedDB, asks for the passphrase if the user
//! set one, and calls [`run`], which loads the fonts and runs GPUI's web platform
//! on a canvas filling the page. The backends run in the page
//! too: Matrix keeps its stores in IndexedDB, and XMPP connects over
//! WebSocket or BOSH. What the UI needs from the platform (picking, saving
//! and opening files, notifications) goes through the browser's own APIs.
//! `sw.js` is its service worker, for the messages that come while no tab is
//! open.
#![cfg(target_family = "wasm")]

mod audio;
mod calls;
mod camera;
mod files;
mod location;
mod logging;
mod notifications;
mod push;
mod video;
mod webm;

use std::rc::Rc;

use caelum_core::Storage;
use gpui::TaskExt as _;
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

/// Tells the other tabs that the passphrase changed: they load again, as
/// theirs no longer fits the kept files.
fn lock_channel() -> String {
    format!("{}-lock", caelum_core::app().slug)
}

unsafe extern "C" {
    /// The linker's function that registers GPUI's actions, among others.
    safe fn __wasm_call_ctors();
}

/// Registers what the crates want to have registered before anything runs.
/// Without a call of its own, the linker has every call into the module do
/// that again. The app's module calls this as it starts.
pub fn start() {
    __wasm_call_ctors();
}

/// Loads the kept files, once, before [`run`]. Returns whether they are
/// locked, so that `index.html` asks for the passphrase.
#[wasm_bindgen]
pub async fn load() -> Result<bool, JsValue> {
    logging::init();
    keep_storage();
    caelum_core::fs::load().await?;
    Ok(Storage::locked(&root()?))
}

fn root() -> Result<std::path::PathBuf, JsValue> {
    Storage::default_root().ok_or_else(|| "no data directory".into())
}

/// Starts Caelum, with the passphrase if [`load`] found it locked. Returns
/// `false` if that is wrong. `index.html` shows the error if it fails.
#[wasm_bindgen]
pub async fn run(passphrase: Option<String>) -> Result<bool, JsValue> {
    let storage = match passphrase {
        Some(passphrase) => Storage::unlock(root()?, &passphrase),
        None => Storage::new(root()?, false).map(Some),
    };
    let Some(storage) = storage.map_err(|e| format!("cannot open storage: {e:#}"))? else {
        return Ok(false);
    };
    let (fonts, camera) = futures_util::join!(load_fonts(), camera::scanner());
    let fonts = fonts?;
    gpui_platform::single_threaded_web()
        .with_assets(caelum_ui::Assets)
        .run(move |cx| {
            if let Err(e) = cx.text_system().add_fonts(fonts) {
                log::error!("cannot load the fonts: {e:#}");
            }
            caelum_ui::init(cx);
            if reduced_motion() {
                cx.set_reduce_motion(true);
            }
            let hooks = hooks(storage.root(), camera);
            // The page is the window: the browser owns its size.
            caelum_ui::open_main_window(storage, hooks, true, cx).detach_and_log_err(cx);
        });
    Ok(true)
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

fn hooks(root: &std::path::Path, camera: Option<caelum_ui::QrScanner>) -> caelum_ui::PlatformHooks {
    let (act, actions) = async_channel::unbounded();
    if let Some(opened) = push::opened_with() {
        let _ = act.try_send(opened);
    }
    let (web_push, push_hooks) = push::WebPush::start(act.clone()).unzip();
    let notifier = notifications::WebNotifier::start(web_push, act);
    caelum_ui::PlatformHooks {
        notifier: Some(Rc::new(notifier)),
        notification_actions: Some(actions),
        push: push_hooks,
        pick_file: Some(files::picker(root.join("media").join("uploads"))),
        save_download: Some(files::downloader()),
        open_file: Some(files::opener()),
        qr_scanner: camera,
        locate: location::locator(),
        follow_location: location::follower(),
        audio: Some(Rc::new(audio::WebAudio::default())),
        video: Some(Rc::new(video::WebVideo)),
        calls: calls::device(),
        passphrase_changed: Some(Rc::new(|| {
            let told = web_sys::BroadcastChannel::new(&lock_channel())
                .and_then(|channel| channel.post_message(&JsValue::TRUE).map(|()| channel));
            match told {
                Ok(channel) => channel.close(),
                Err(e) => log::warn!("other tabs keep the old passphrase: {e:?}"),
            }
        })),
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
