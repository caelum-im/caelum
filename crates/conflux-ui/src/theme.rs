//! Colors and the light/dark switch, built on gpui-base's semantic tokens.

use gpui::{App, Hsla, SharedString, WindowAppearance, hsla};
use gpui_base::{ColorTokens, Theme, ThemeAppearance};

/// Follows the system appearance.
pub fn apply(appearance: WindowAppearance, cx: &mut App) {
    let dark = matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let theme = Theme::global_mut(cx);
    theme.appearance = if dark {
        ThemeAppearance::Dark
    } else {
        ThemeAppearance::Light
    };
    theme.tokens.colors = if dark {
        ColorTokens::dark()
    } else {
        ColorTokens::light()
    };
    cx.refresh_windows();
}

/// Points the theme's fonts at ones the system has, and returns the
/// sans-serif one.
///
/// GPUI renders its ".SystemUIFont" name as IBM Plex Sans on Linux, which Zed
/// ships with but most desktops lack. When it is missing, use the desktop's
/// fontconfig `sans-serif` font instead. Other platforms resolve the name
/// themselves.
///
/// GPUI panics when it finds neither a font nor any of its fallbacks, so the
/// monospace font, DejaVu Sans Mono by default outside macOS and Windows,
/// must exist too: Android has Droid Sans Mono instead.
pub fn apply_ui_font(cx: &mut App) -> SharedString {
    if let Some(family) = ui_font_family(cx) {
        log::info!("UI font: {family}");
        Theme::global_mut(cx).tokens.typography.sans = family;
    }
    if let Some(family) = mono_font_family(cx) {
        log::info!("Monospace font: {family}");
        Theme::global_mut(cx).tokens.typography.mono = family;
    }
    Theme::global(cx).tokens.typography.sans
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn ui_font_family(cx: &App) -> Option<SharedString> {
    let installed = cx.text_system().all_font_names();
    let has = |family: &str| installed.iter().any(|name| name == family);
    if has("IBM Plex Sans") {
        return None;
    }
    desktop_font("sans-serif")
        .into_iter()
        .chain(["Noto Sans", "Cantarell", "DejaVu Sans", "Liberation Sans"].map(String::from))
        .find(|family| has(family))
        .map(SharedString::from)
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
fn ui_font_family(_: &App) -> Option<SharedString> {
    None
}

/// A monospace font the system has, when the theme's is missing; the
/// sans-serif font when there is none.
fn mono_font_family(cx: &App) -> Option<SharedString> {
    let installed = cx.text_system().all_font_names();
    let has = |family: &str| installed.iter().any(|name| name == family);
    let typography = &Theme::global(cx).tokens.typography;
    if has(&typography.mono) {
        return None;
    }
    let mono = desktop_font("monospace")
        .into_iter()
        .chain(
            [
                "Droid Sans Mono",
                "Roboto Mono",
                "DejaVu Sans Mono",
                "Noto Sans Mono",
                "Liberation Mono",
                "Cascadia Mono",
                "Consolas",
            ]
            .map(String::from),
        )
        .find(|family| has(family))
        .map(SharedString::from);
    Some(mono.unwrap_or_else(|| typography.sans.clone()))
}

/// The desktop's font for a generic family such as `monospace`.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn desktop_font(generic: &str) -> Option<String> {
    fontconfig::Fontconfig::new()
        .and_then(|fc| fc.find(generic, None))
        .map(|font| font.name)
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
fn desktop_font(_: &str) -> Option<String> {
    None
}

/// The colors views use, read once per render.
#[derive(Clone, Copy)]
pub struct Palette {
    pub background: Hsla,
    pub foreground: Hsla,
    pub surface: Hsla,
    pub muted: Hsla,
    pub muted_foreground: Hsla,
    pub primary: Hsla,
    pub primary_foreground: Hsla,
    pub accent: Hsla,
    pub destructive: Hsla,
    pub destructive_foreground: Hsla,
    pub border: Hsla,
    pub input: Hsla,
    pub ring: Hsla,
    pub dark: bool,
}

impl Palette {
    pub fn get(cx: &App) -> Self {
        let theme = Theme::global(cx);
        let c = theme.tokens.colors;
        Self {
            background: c.background,
            foreground: c.foreground,
            surface: c.surface,
            muted: c.muted,
            muted_foreground: c.muted_foreground,
            primary: c.primary,
            primary_foreground: c.primary_foreground,
            accent: c.accent,
            destructive: c.destructive,
            destructive_foreground: c.destructive_foreground,
            border: c.border,
            input: c.input,
            ring: c.ring,
            dark: theme.appearance == ThemeAppearance::Dark,
        }
    }

    /// Bubble color for other people's messages.
    pub fn bubble(&self) -> Hsla {
        self.muted
    }

    /// A stable avatar color for an id.
    pub fn avatar(&self, id: &str) -> Hsla {
        let hash = id.bytes().fold(2166136261u32, |h, b| {
            (h ^ u32::from(b)).wrapping_mul(16777619)
        });
        let hue = (hash % 360) as f32 / 360.0;
        if self.dark {
            hsla(hue, 0.45, 0.42, 1.0)
        } else {
            hsla(hue, 0.55, 0.55, 1.0)
        }
    }

    /// A readable text color for a sender name, matching their avatar hue.
    pub fn sender(&self, id: &str) -> Hsla {
        let mut color = self.avatar(id);
        color.l = if self.dark { 0.72 } else { 0.4 };
        color
    }

    /// The dot color for a contact's availability.
    pub fn presence(&self, presence: conflux_core::Presence) -> Hsla {
        use conflux_core::Presence;
        match presence {
            Presence::Online => hsla(142.0 / 360.0, 0.6, 0.42, 1.0),
            Presence::Away => hsla(38.0 / 360.0, 0.92, 0.5, 1.0),
            Presence::Busy => self.destructive,
            Presence::Offline => self.muted_foreground,
        }
    }

    /// The color of the "read" ticks on an own message's bubble, which uses
    /// the primary color: a light blue on the dark light-theme primary, a
    /// deeper blue on the light dark-theme one.
    pub fn read_receipt(&self) -> Hsla {
        if self.dark {
            hsla(212.0 / 360.0, 0.85, 0.45, 1.0)
        } else {
            hsla(200.0 / 360.0, 0.9, 0.72, 1.0)
        }
    }

    /// Matrix green and XMPP blue, for the small protocol badges.
    pub fn protocol(&self, protocol: conflux_core::Protocol) -> Hsla {
        match protocol {
            conflux_core::Protocol::Matrix => hsla(160.0 / 360.0, 0.7, 0.38, 1.0),
            conflux_core::Protocol::Xmpp => hsla(212.0 / 360.0, 0.75, 0.5, 1.0),
        }
    }
}
