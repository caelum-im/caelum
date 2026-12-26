// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The latest picture of someone in a call, on its way to the UI.

#[cfg(not(target_family = "wasm"))]
use std::sync::{Arc, Mutex, PoisonError};

/// A picture to show: rows of BGRA pixels without padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// The latest picture of someone. The UI takes it whenever it draws, so what
/// it is too slow for is never drawn.
#[cfg(not(target_family = "wasm"))]
#[derive(Default)]
pub struct View(Mutex<Option<Picture>>);

#[cfg(not(target_family = "wasm"))]
impl View {
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// The latest picture, if there is one that was not taken yet.
    pub fn take(&self) -> Option<Picture> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }

    pub(crate) fn show(&self, picture: Picture) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(picture);
    }
}
