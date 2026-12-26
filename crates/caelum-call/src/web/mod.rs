// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Calls in the browser, whose own WebRTC does the work: it connects,
//! encodes, plays the sound and takes the echo out. What is left is to agree
//! with the other side, to draw the pictures, and the encryption of group
//! calls.

mod frames;
pub(crate) mod group;
mod media;
mod peer;
pub(crate) mod session;
pub(crate) mod socket;
pub(crate) mod view;

use wasm_bindgen::prelude::*;

/// What a call uses of this device: the browser asks the user which.
#[derive(Clone, Copy, Debug, Default)]
pub struct Devices;

impl Devices {
    /// Whether the user can share a screen here.
    pub fn can_share_screen(&self) -> bool {
        media::can_share_screen()
    }
}

/// What a failure says, for the log.
fn describe(value: &JsValue) -> String {
    value
        .dyn_ref::<js_sys::Error>()
        .map(|e| String::from(e.message()))
        .or_else(|| value.as_string())
        .unwrap_or_else(|| format!("{value:?}"))
}

fn error(value: JsValue) -> anyhow::Error {
    anyhow::anyhow!(describe(&value))
}
