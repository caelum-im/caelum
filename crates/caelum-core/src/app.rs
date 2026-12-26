// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Which app this is. Anemo speaks Matrix and Vireo speaks XMPP; everything
//! else about them is the same code, which asks [`app`] what to call itself
//! and leaves the accounts to the [`Backend`] the app came with. That way
//! neither app links the other's protocol.

use std::future::Future;
use std::pin::Pin;
use std::sync::OnceLock;

use crate::backend::BackendContext;
use crate::model::{AccountId, Protocol};
use crate::storage::Storage;

/// What tells the apps apart. The names in here are also those that what an
/// app keeps goes by: changing one loses the data of whoever has the app.
pub struct AppInfo {
    pub name: &'static str,
    /// The name of its program, its data directory and its browser storage.
    pub slug: &'static str,
    /// Its identity towards the desktop: the desktop entry, macOS bundle
    /// identifier, Windows AppUserModelID, notification source, and the
    /// service its secrets are under in the credential store.
    pub id: &'static str,
    /// The id it had before, which older installs have their secrets under.
    pub former_id: Option<&'static str>,
    /// What its accounts speak.
    pub protocol: Protocol,
    /// The accent on the light theme and on the dark one.
    pub accent: (u32, u32),
    /// The icon, as SVG.
    pub logo: &'static [u8],
    /// The same as PNG, 32, 64 and 128 pixels wide.
    pub icons: [&'static [u8]; 3],
}

macro_rules! artwork {
    ($app:literal, $file:literal) => {
        include_bytes!(concat!("../../../apps/", $app, "/icons/", $file))
    };
}

/// The Matrix app.
pub static ANEMO: AppInfo = AppInfo {
    name: "Anemo",
    slug: "anemo",
    id: "im.caelum.Anemo",
    former_id: Some("im.anemo.Anemo"),
    protocol: Protocol::Matrix,
    accent: (0x0B7A69, 0x17C3A6),
    logo: artwork!("anemo", "icon.svg"),
    icons: [
        artwork!("anemo", "icon-32.png"),
        artwork!("anemo", "icon-64.png"),
        artwork!("anemo", "icon-128.png"),
    ],
};

/// The XMPP app.
pub static VIREO: AppInfo = AppInfo {
    name: "Vireo",
    slug: "vireo",
    id: "im.caelum.Vireo",
    former_id: None,
    protocol: Protocol::Xmpp,
    accent: (0x3F7A16, 0x9CCC3C),
    logo: artwork!("vireo", "icon.svg"),
    icons: [
        artwork!("vireo", "icon-32.png"),
        artwork!("vireo", "icon-64.png"),
        artwork!("vireo", "icon-128.png"),
    ],
};

/// A running account. In the browser it stays on the page's only thread.
#[cfg(not(target_family = "wasm"))]
pub type BackendFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
#[cfg(target_family = "wasm")]
pub type BackendFuture = Pin<Box<dyn Future<Output = ()>>>;

/// What runs the app's accounts.
pub struct Backend {
    /// Runs one account until it is told to stop.
    pub run: fn(BackendContext) -> BackendFuture,
    /// Until when the account shares the user's live location, in
    /// milliseconds since 1970, if it does.
    pub live_share_until: fn(&Storage, &AccountId) -> Option<i64>,
}

impl Backend {
    /// Runs nothing, for tests and demos: an account stops at once.
    pub const NONE: Self = Self {
        run: |ctx| Box::pin(async move { drop(ctx) }),
        live_share_until: |_, _| None,
    };
}

static STARTED: OnceLock<(&'static AppInfo, Backend)> = OnceLock::new();

/// Says which app this is, before anything else runs. Only the first call
/// counts.
pub fn start_app(app: &'static AppInfo, backend: Backend) {
    let _ = STARTED.set((app, backend));
}

/// The app this is. Tests, which start none, are Anemo.
pub fn app() -> &'static AppInfo {
    STARTED.get().map_or(&ANEMO, |(app, _)| app)
}

static LICENSES: OnceLock<&'static str> = OnceLock::new();

/// Gives the licenses of what the app is built from, `apps/<app>/licenses.json`,
/// to those programs that can show them. Only the first call counts.
pub fn set_licenses(json: &'static str) {
    let _ = LICENSES.set(json);
}

/// See [`set_licenses`].
pub fn licenses() -> Option<&'static str> {
    LICENSES.get().copied()
}

fn backend() -> &'static Backend {
    STARTED.get().map_or(&Backend::NONE, |(_, backend)| backend)
}

/// Runs an account until it is told to stop.
pub fn run_account(ctx: BackendContext) -> BackendFuture {
    (backend().run)(ctx)
}

/// See [`Backend::live_share_until`].
pub fn live_share_until(storage: &Storage, account: &AccountId) -> Option<i64> {
    (backend().live_share_until)(storage, account)
}
