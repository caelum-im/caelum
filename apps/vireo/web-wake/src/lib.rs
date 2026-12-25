//! Vireo in the browser's service worker. `sw.js` calls what
//! `caelum-web-wake` exports.
#![cfg(target_family = "wasm")]

use caelum_web_wake as _;

#[wasm_bindgen::prelude::wasm_bindgen(start)]
fn start() {
    caelum_core::start_app(&caelum_core::VIREO, caelum_xmpp::BACKEND);
}
