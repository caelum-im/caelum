// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Anemo in the browser. `index.html` calls what `caelum-web` exports.
#![cfg(target_family = "wasm")]

#[wasm_bindgen::prelude::wasm_bindgen(start)]
fn start() {
    caelum_web::start();
    caelum_core::start_app(&caelum_core::ANEMO, caelum_matrix::BACKEND);
    caelum_core::set_licenses(include_str!("../../licenses.json"));
}
