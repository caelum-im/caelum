// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Files between the page and the user: picking one to send through a file
//! input, and handing one over as a download or in a new tab. Files on the
//! Caelum side are those of `caelum_core::fs`, in the page's memory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use caelum_ui::{DownloadSaver, FileOpener, FilePicker};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

/// How long the address of a file handed to the browser stays valid.
const URL_LIFETIME_MS: i32 = 60_000;

/// Opens the browser's file chooser, and copies the file the user picks
/// into a folder of its own under `dir`, keeping its name.
pub fn picker(dir: PathBuf) -> FilePicker {
    Arc::new(move || {
        let (tx, rx) = async_channel::bounded(1);
        if let Err(e) = choose(dir.clone(), tx.clone()) {
            let _ = tx.try_send(Err(format!("Cannot choose a file here: {e}")));
        }
        rx
    })
}

fn choose(dir: PathBuf, tx: async_channel::Sender<Result<PathBuf, String>>) -> Result<(), String> {
    let document = web_sys::window()
        .and_then(|w| w.document())
        .ok_or("no document")?;
    let input: web_sys::HtmlInputElement = document
        .create_element("input")
        .map_err(describe)?
        .dyn_into()
        .map_err(|_| "not an input")?;
    input.set_type("file");
    let picked = input.clone();
    // Dropping the sender, when the user cancels, says nothing was picked.
    let cancel_tx = std::cell::RefCell::new(Some(tx.clone()));
    let on_cancel = Closure::<dyn FnMut()>::new(move || {
        cancel_tx.borrow_mut().take();
    });
    input
        .add_event_listener_with_callback("cancel", on_cancel.as_ref().unchecked_ref())
        .map_err(describe)?;
    on_cancel.forget();
    let on_change = Closure::once_into_js(move || {
        let Some(file) = picked.files().and_then(|files| files.get(0)) else {
            return;
        };
        wasm_bindgen_futures::spawn_local(async move {
            let _ = tx.send(copy_in(&file, &dir).await).await;
        });
    });
    input.set_onchange(Some(on_change.unchecked_ref()));
    // The input need not be in the document; clicking it opens the chooser,
    // as long as this runs while the browser handles the user's click.
    input.click();
    Ok(())
}

async fn copy_in(file: &web_sys::File, dir: &Path) -> Result<PathBuf, String> {
    let buffer = JsFuture::from(file.array_buffer())
        .await
        .map_err(|e| format!("Could not read the file: {}", describe(e)))?;
    let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
    // A folder per file keeps two files of the same name apart.
    let stamp = js_sys::Date::now() as u64;
    let name = Path::new(&file.name())
        .file_name()
        .map(|n| n.to_owned())
        .unwrap_or_else(|| "file".into());
    let path = dir.join(stamp.to_string()).join(name);
    caelum_core::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Hands a saved file to the browser as a download under `name`.
pub fn downloader() -> DownloadSaver {
    Arc::new(|path, name| {
        let url = object_url(path, caelum_core::media::guess_mime(name).as_deref())?;
        download(&url, name)?;
        Ok("your downloads".to_owned())
    })
}

/// Opens a downloaded picture, video or sound in a new tab, where the
/// browser shows or plays it. Where the browser blocks the tab, it is
/// downloaded instead.
pub fn opener() -> FileOpener {
    Arc::new(|path, mime| {
        let url = object_url(path, Some(mime))?;
        let window = web_sys::window().ok_or("no window")?;
        match window.open_with_url_and_target(&url, "_blank") {
            Ok(Some(_)) => Ok(()),
            _ => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "file".into());
                download(&url, &name)
            }
        }
    })
}

/// A `blob:` address for the file at `path`, valid until it is revoked.
pub(crate) fn blob_url(path: &Path, mime: Option<&str>) -> Result<String, String> {
    let bytes = caelum_core::fs::read(path).map_err(|e| format!("Could not read it: {e}"))?;
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes.as_slice()));
    let options = web_sys::BlobPropertyBag::new();
    if let Some(mime) = mime {
        options.set_type(mime);
    }
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options)
        .map_err(describe)?;
    web_sys::Url::create_object_url_with_blob(&blob).map_err(describe)
}

/// A `blob:` address for the file at `path`, valid for a minute.
fn object_url(path: &Path, mime: Option<&str>) -> Result<String, String> {
    let url = blob_url(path, mime)?;
    let revoke = url.clone();
    let revoke = Closure::once_into_js(move || {
        let _ = web_sys::Url::revoke_object_url(&revoke);
    });
    if let Some(window) = web_sys::window() {
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(
            revoke.unchecked_ref(),
            URL_LIFETIME_MS,
        );
    }
    Ok(url)
}

fn download(url: &str, name: &str) -> Result<(), String> {
    let document = web_sys::window()
        .and_then(|w| w.document())
        .ok_or("no document")?;
    let link: web_sys::HtmlAnchorElement = document
        .create_element("a")
        .map_err(describe)?
        .dyn_into()
        .map_err(|_| "not a link")?;
    link.set_href(url);
    link.set_download(name);
    link.click();
    Ok(())
}

pub(crate) fn describe(value: JsValue) -> String {
    value
        .dyn_ref::<js_sys::Error>()
        .map(|e| String::from(e.message()))
        .or_else(|| value.as_string())
        .unwrap_or_else(|| format!("{value:?}"))
}
