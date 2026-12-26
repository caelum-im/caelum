// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! What the Matrix backend does differently in the browser: stores in
//! IndexedDB, and the OAuth 2.0 redirect back to Anemo's own page.

use anyhow::{Result, anyhow};
use futures_util::FutureExt as _;
use matrix_sdk::reqwest::Url;
use wasm_bindgen::JsCast as _;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;

/// The channel the sign-in page in the popup hands its redirect to. The
/// page's script (`index.html` of caelum-web) posts the query string of
/// the URL it was opened with.
const REDIRECT_CHANNEL: &str = "anemo-oauth";

/// Deletes the IndexedDB databases of the stores named `prefix`: those the
/// browser lists under that name, or else those matrix-sdk 0.20 opens.
pub async fn delete_stores(prefix: &str) -> Result<()> {
    let factory =
        caelum_core::fs::indexed_db().ok_or_else(|| anyhow!("this browser keeps no IndexedDB"))?;
    let names = match listed_databases(&factory).await {
        Some(names) => names
            .into_iter()
            .filter(|name| name == prefix || name.starts_with(&format!("{prefix}::")))
            .collect(),
        None => [
            "",
            "::matrix-sdk-crypto",
            "::matrix-sdk-crypto-meta",
            "::event_cache",
            "::media",
        ]
        .iter()
        .map(|suffix| format!("{prefix}{suffix}"))
        .collect::<Vec<_>>(),
    };
    for name in names {
        log::info!("deleting the store {name}");
        factory.delete_database(&name).map_err(js_error)?;
    }
    Ok(())
}

/// The names of the page's IndexedDB databases, where the browser tells
/// them (`IDBFactory.databases()`, which web-sys lacks).
async fn listed_databases(factory: &web_sys::IdbFactory) -> Option<Vec<String>> {
    let databases = js_sys::Reflect::get(factory, &"databases".into())
        .ok()?
        .dyn_into::<js_sys::Function>()
        .ok()?;
    let promise = databases
        .call0(factory)
        .ok()?
        .dyn_into::<js_sys::Promise>()
        .ok()?;
    let listed = JsFuture::from(promise).await.ok()?;
    Some(
        js_sys::Array::from(&listed)
            .iter()
            .filter_map(|info| {
                js_sys::Reflect::get(&info, &"name".into())
                    .ok()?
                    .as_string()
            })
            .collect(),
    )
}

/// Whether the page came over https. Sign-in services want that even
/// where browsers count a page as secure, such as from `localhost`.
pub fn secure_page() -> bool {
    web_sys::window()
        .and_then(|w| w.location().protocol().ok())
        .is_some_and(|protocol| protocol == "https:")
}

/// The page OAuth 2.0 servers send the browser back to: Anemo's own,
/// without its query and fragment.
pub fn redirect_uri() -> Result<Url> {
    let location = web_sys::window()
        .ok_or_else(|| anyhow!("no browser window"))?
        .location();
    let mut url: Url = location.href().map_err(js_error)?.parse()?;
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// The page's address, which OAuth 2.0 servers show as the client's home
/// page and check redirects against.
pub fn client_uri() -> Result<Url> {
    let mut url = redirect_uri()?;
    url.set_path("/");
    Ok(url)
}

/// Resolves with the query string of the redirect once the sign-in page
/// hands it over, or with `None` if the browser cannot listen.
pub fn redirected() -> impl std::future::Future<Output = Option<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    let channel = match web_sys::BroadcastChannel::new(REDIRECT_CHANNEL) {
        Ok(channel) => channel,
        Err(e) => {
            log::error!("cannot listen for the sign-in redirect: {e:?}");
            return futures_util::future::ready(None).left_future();
        }
    };
    let mut tx = Some(tx);
    let on_message =
        Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
            if let (Some(query), Some(tx)) = (event.data().as_string(), tx.take()) {
                let _ = tx.send(query);
            }
        });
    channel.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    async move {
        let query = rx.await.ok();
        channel.set_onmessage(None);
        channel.close();
        drop(on_message);
        query
    }
    .right_future()
}

fn js_error(value: wasm_bindgen::JsValue) -> anyhow::Error {
    anyhow!(
        "{}",
        value
            .dyn_ref::<js_sys::Error>()
            .map(|e| String::from(e.message()))
            .or_else(|| value.as_string())
            .unwrap_or_else(|| format!("{value:?}"))
    )
}
