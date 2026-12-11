//! The Conflux user interface, shared by the desktop and Android builds.
//!
//! The platform entry points create the GPUI application, then call
//! [`init`] and [`open_main_window`]. Platform-specific facts the UI needs
//! (safe-area insets, on-screen keyboard height) come in through
//! [`PlatformHooks`], so this crate does not depend on gpui-mobile.

mod app;
mod icons;
mod keys;
mod login;
mod security;
mod state;
mod theme;
mod widgets;

use std::sync::Arc;

use conflux_core::Storage;
use gpui::{App, AppContext as _, Bounds, WindowBounds, WindowOptions, px, size};

pub use app::ConfluxApp;
pub use icons::Assets;
pub use state::ChatState;

#[cfg(feature = "demo")]
pub mod demo;

/// Insets in logical pixels that content must avoid (status bar, notch,
/// navigation bar).
#[derive(Clone, Copy, Debug, Default)]
pub struct Insets {
    pub top: f32,
    pub bottom: f32,
    pub left: f32,
    pub right: f32,
}

/// Opens a web page in the browser.
pub type UrlOpener = Arc<dyn Fn(&str)>;

/// Callbacks into the platform layer. Desktop leaves them unset.
#[derive(Clone, Default)]
pub struct PlatformHooks {
    pub safe_area: Option<Arc<dyn Fn() -> Insets>>,
    pub keyboard_height: Option<Arc<dyn Fn() -> f32>>,
    /// Enter pressed on the soft keyboard, which reaches GPUI only as text.
    pub soft_enter: Option<async_channel::Receiver<()>>,
    /// Opens a web page in the browser, where GPUI's `open_url` cannot.
    pub open_url: Option<UrlOpener>,
}

impl PlatformHooks {
    /// Opens a web page in the user's browser.
    pub fn open_url(&self, url: &str, cx: &App) {
        match &self.open_url {
            Some(open) => open(url),
            None => cx.open_url(url),
        }
    }

    pub fn safe_area(&self) -> Insets {
        self.safe_area.as_ref().map(|f| f()).unwrap_or_default()
    }

    pub fn keyboard_height(&self) -> f32 {
        self.keyboard_height.as_ref().map(|f| f()).unwrap_or(0.)
    }
}

/// Switches between the light and dark theme.
pub fn set_appearance(appearance: gpui::WindowAppearance, cx: &mut App) {
    theme::apply(appearance, cx);
}

/// Global setup; call once before opening windows.
pub fn init(cx: &mut App) {
    gpui_base::init(cx);
    theme::apply(cx.window_appearance(), cx);
    theme::apply_ui_font(cx);
}

/// Opens the main window. `fullscreen` is for phones, where the system owns
/// the window size.
pub fn open_main_window(
    storage: Storage,
    hooks: PlatformHooks,
    fullscreen: bool,
    cx: &mut App,
) -> anyhow::Result<()> {
    let chat = cx.new(|cx| ChatState::new(storage, cx));
    let options = if fullscreen {
        WindowOptions {
            window_bounds: None,
            ..Default::default()
        }
    } else {
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1100.), px(720.)),
                cx,
            ))),
            window_min_size: Some(size(px(360.), px(480.))),
            app_id: Some("rocks.conflux.Conflux".into()),
            titlebar: Some(gpui::TitlebarOptions {
                title: Some("Conflux".into()),
                ..Default::default()
            }),
            ..Default::default()
        }
    };
    let shutdown_chat = chat.clone();
    // GPUI waits up to its SHUTDOWN_TIMEOUT (200 ms) for this.
    cx.on_app_quit(move |cx| shutdown_chat.update(cx, |chat, _| chat.shutdown()))
        .detach();
    // Everything in the window, overlays included, inherits the root's font.
    let font = gpui_base::Theme::global(cx).tokens.typography.sans;
    let soft_enter = hooks.soft_enter.clone();
    let window = cx.open_window(options, |window, cx| {
        let view = cx.new(|cx| ConfluxApp::new(chat, hooks, window, cx));
        cx.new(|cx| gpui::Styled::font_family(gpui_base::Root::new(view, window, cx), font))
    })?;
    keys::install(window.into(), soft_enter, cx);
    cx.activate(true);
    Ok(())
}
