// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Turning matrix-sdk's errors into `anyhow` ones.
//!
//! In the browser matrix-sdk's errors are neither `Send` nor `Sync`, as its
//! futures stay on the browser's one thread, while `anyhow::Error` must be
//! both. [`SdkResult::into_anyhow`] converts either way: as `?` would on
//! native platforms, and through a wrapper in the browser.

/// Converts a result's error into an `anyhow::Error`, whatever threads it
/// may go to.
pub trait SdkResult<T> {
    fn into_anyhow(self) -> anyhow::Result<T>;
}

#[cfg(not(target_family = "wasm"))]
impl<T, E> SdkResult<T> for Result<T, E>
where
    E: std::error::Error + Send + Sync + 'static,
{
    fn into_anyhow(self) -> anyhow::Result<T> {
        Ok(self?)
    }
}

#[cfg(target_family = "wasm")]
impl<T, E> SdkResult<T> for Result<T, E>
where
    E: std::error::Error + 'static,
{
    fn into_anyhow(self) -> anyhow::Result<T> {
        self.map_err(|e| anyhow::Error::new(Local(Box::new(e))))
    }
}

/// An error of the browser's one thread.
#[cfg(target_family = "wasm")]
struct Local(Box<dyn std::error::Error>);

// The browser build has no threads (see the check below), so nothing is
// ever sent or shared between them.
#[cfg(target_family = "wasm")]
#[cfg(not(target_feature = "atomics"))]
unsafe impl Send for Local {}
#[cfg(target_family = "wasm")]
#[cfg(not(target_feature = "atomics"))]
unsafe impl Sync for Local {}

#[cfg(all(target_family = "wasm", target_feature = "atomics"))]
compile_error!("caelum-matrix assumes a single-threaded browser build");

#[cfg(target_family = "wasm")]
impl std::fmt::Debug for Local {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

#[cfg(target_family = "wasm")]
impl std::fmt::Display for Local {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(target_family = "wasm")]
impl std::error::Error for Local {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source()
    }
}
