//! Anemo in the browser. `index.html` calls what `caelum-web` exports.
#![cfg(target_family = "wasm")]

#[wasm_bindgen::prelude::wasm_bindgen(start)]
fn start() {
    caelum_web::start();
    caelum_core::start_app(&caelum_core::ANEMO, caelum_matrix::BACKEND);
}
