//! Colors and the light/dark switch, built on gpui-base's semantic tokens.

use gpui::{App, Hsla, SharedString, WindowAppearance, hsla};
use gpui_base::{ColorTokens, Theme, ThemeAppearance};

/// One theme's colors: the Anemo Twilight palette.
struct Scheme {
    background: u32,
    sidebar: u32,
    surface: u32,
    surface_elevated: u32,
    border: u32,
    text_primary: u32,
    text_secondary: u32,
    text_muted: u32,
    accent: u32,
    accent_hover: u32,
    accent_pressed: u32,
    on_accent: u32,
    secondary: u32,
    hover: u32,
    selected: u32,
    focus_ring: u32,
    message_incoming: u32,
    message_outgoing: u32,
    mention: u32,
    success: u32,
    warning: u32,
    error: u32,
    info: u32,
}

const DARK: Scheme = Scheme {
    background: 0x1c2030,
    sidebar: 0x141722,
    surface: 0x24283b,
    surface_elevated: 0x2e3348,
    border: 0x3b4156,
    text_primary: 0xeff0ff,
    text_secondary: 0xb0b6ca,
    text_muted: 0x8c93ad,
    accent: 0xb5c9ff,
    accent_hover: 0xcbd6ff,
    accent_pressed: 0x95aaee,
    on_accent: 0x24283b,
    secondary: 0xc5adeb,
    hover: 0x2e3348,
    selected: 0x3d456d,
    focus_ring: 0xb5c9ff,
    message_incoming: 0x2e3348,
    message_outgoing: 0x3d456d,
    mention: 0x4e588c,
    success: 0x83d6b2,
    warning: 0xe9c180,
    error: 0xe995a5,
    info: 0x91c4f2,
};

const LIGHT: Scheme = Scheme {
    background: 0xf5f6fa,
    sidebar: 0xe8eaf2,
    surface: 0xffffff,
    surface_elevated: 0xf5f6fa,
    border: 0xd2d6e3,
    text_primary: 0x24283b,
    text_secondary: 0x51586f,
    text_muted: 0x6d748e,
    accent: 0x4e588c,
    accent_hover: 0x3d456d,
    accent_pressed: 0x2d334f,
    on_accent: 0xffffff,
    secondary: 0x8063b0,
    hover: 0xe0e5ff,
    selected: 0xcbd6ff,
    focus_ring: 0x626eaa,
    message_incoming: 0xe8eaf2,
    message_outgoing: 0xcbd6ff,
    mention: 0xe0e5ff,
    success: 0x317c60,
    warning: 0x94651e,
    error: 0xae4058,
    info: 0x356dab,
};

fn scheme(dark: bool) -> &'static Scheme {
    if dark { &DARK } else { &LIGHT }
}

fn color(hex: u32) -> Hsla {
    gpui::rgb(hex).into()
}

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
    let s = scheme(dark);
    // gpui-base's tokens, as its own widgets read them. `muted` fills
    // quiet controls and others' messages; `accent` is the hover wash.
    let mut colors = if dark {
        ColorTokens::dark()
    } else {
        ColorTokens::light()
    };
    colors.background = color(s.background);
    colors.foreground = color(s.text_primary);
    colors.surface = color(s.surface);
    colors.surface_foreground = color(s.text_primary);
    colors.primary = color(s.accent);
    colors.primary_foreground = color(s.on_accent);
    colors.secondary = color(s.surface_elevated);
    colors.secondary_foreground = color(s.text_primary);
    colors.muted = color(s.message_incoming);
    colors.muted_foreground = color(s.text_secondary);
    colors.accent = color(s.hover);
    colors.accent_foreground = color(s.text_primary);
    colors.destructive = color(s.error);
    colors.destructive_foreground = color(s.on_accent);
    colors.border = color(s.border);
    colors.input = color(s.border);
    colors.ring = color(s.focus_ring);
    colors.selection = color(s.accent).alpha(0.3);
    crate::widgets::set_focus_ring(colors.ring);
    theme.tokens.colors = colors;
    cx.refresh_windows();
}

/// Fonts tried, in order, for characters the UI font lacks. The color emoji
/// font comes first: otherwise Linux finds monochrome smileys in DejaVu Sans
/// and other text fonts before it, and the picker mixes outlines with color.
pub fn font_fallbacks() -> gpui::FontFallbacks {
    gpui::FontFallbacks::from_fonts(
        [
            "Noto Color Emoji",
            "Apple Color Emoji",
            "Segoe UI Emoji",
            "Twemoji",
            "JoyPixels",
        ]
        .map(String::from)
        .to_vec(),
    )
}

/// The type scale: a few sizes with clear steps, so names, message text and
/// details read apart at a glance.
pub trait Type: gpui::Styled + Sized {
    /// Times, counts and other details.
    fn t_meta(self) -> Self {
        self.text_size(gpui::px(12.)).line_height(gpui::px(16.))
    }
    /// Secondary lines: previews, explanations, labels.
    fn t_small(self) -> Self {
        self.text_size(gpui::px(14.)).line_height(gpui::px(20.))
    }
    /// Message text.
    fn t_body(self) -> Self {
        self.text_size(gpui::px(15.)).line_height(gpui::px(21.))
    }
    /// Names in lists.
    fn t_name(self) -> Self {
        self.text_size(gpui::px(16.)).line_height(gpui::px(22.))
    }
    /// A pane's title.
    fn t_title(self) -> Self {
        self.text_size(gpui::px(18.))
            .line_height(gpui::px(24.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
    }
    /// A dialog's or screen's heading.
    fn t_heading(self) -> Self {
        self.text_size(gpui::px(22.))
            .line_height(gpui::px(28.))
            .font_weight(gpui::FontWeight::BOLD)
    }
}

impl<T: gpui::Styled> Type for T {}

/// The web page loads these same files alongside the WebAssembly module.
#[cfg(not(target_family = "wasm"))]
const INTER: &[&[u8]] = &[
    include_bytes!("../assets/inter/Inter-Regular.ttf"),
    include_bytes!("../assets/inter/Inter-Medium.ttf"),
    include_bytes!("../assets/inter/Inter-SemiBold.ttf"),
    include_bytes!("../assets/inter/Inter-Bold.ttf"),
    include_bytes!("../assets/inter/Inter-Italic.ttf"),
    include_bytes!("../assets/inter/Inter-BoldItalic.ttf"),
];

/// Keep the licence with the embedded fonts in native builds.
#[cfg(not(target_family = "wasm"))]
#[used]
static INTER_LICENSE: &str = include_str!("../assets/inter/LICENSE.txt");

/// Register the UI faces before opening any windows or choosing a fallback
/// for systems without a monospace font.
pub fn apply_ui_font(cx: &mut App) {
    #[cfg(not(target_family = "wasm"))]
    if let Err(error) = cx.text_system().add_fonts(
        INTER
            .iter()
            .map(|&bytes| std::borrow::Cow::Borrowed(bytes))
            .collect(),
    ) {
        log::error!("cannot load bundled Inter fonts: {error:#}");
    }
    Theme::global_mut(cx).tokens.typography.sans = "Inter".into();
    if let Some(family) = mono_font_family(cx) {
        log::info!("Monospace font: {family}");
        Theme::global_mut(cx).tokens.typography.mono = family;
    }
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
    /// The accent as text or an icon on the background.
    pub brand: Hsla,
    /// The accent under the pointer and while pressed.
    pub primary_hover: Hsla,
    pub primary_pressed: Hsla,
    /// What is selected, and action notices.
    pub brand_wash: Hsla,
    /// The second accent, lavender.
    pub secondary: Hsla,
    /// Behind the list of conversations beside a chat.
    pub sidebar: Hsla,
    /// Menus and pickers that float over the rest.
    pub elevated: Hsla,
    /// The quietest text, on the background only: day separators.
    pub faint: Hsla,
    /// The user's own messages.
    pub bubble_own: Hsla,
    /// Behind the mark of a conversation that mentions the user.
    pub mention: Hsla,
    pub success: Hsla,
    /// Warnings: amber, for what needs attention but is not an error.
    pub warning: Hsla,
    pub info: Hsla,
    pub dark: bool,
}

fn luminance(color: Hsla) -> f32 {
    fn linear(v: f32) -> f32 {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }
    let rgb = color.to_rgb();
    0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
}

pub fn contrasting_ink(fill: Hsla) -> Hsla {
    // The crossover of the black and white contrast ratios.
    if luminance(fill) > 0.179 {
        gpui::black()
    } else {
        gpui::white()
    }
}

fn sender_ink(mut color: Hsla, dark: bool) -> Hsla {
    color.l = if dark { 0.72 } else { 0.4 };
    // Keep the avatar hue. Green and yellow need more correction than blue.
    while if dark {
        luminance(color) < 0.34
    } else {
        luminance(color) > 0.13
    } {
        color.l += if dark { 0.025 } else { -0.025 };
    }
    color
}

impl Palette {
    pub fn get(cx: &App) -> Self {
        let theme = Theme::global(cx);
        let c = theme.tokens.colors;
        let dark = theme.appearance == ThemeAppearance::Dark;
        let s = scheme(dark);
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
            brand: color(s.accent),
            primary_hover: color(s.accent_hover),
            primary_pressed: color(s.accent_pressed),
            brand_wash: color(s.selected),
            secondary: color(s.secondary),
            sidebar: color(s.sidebar),
            elevated: color(s.surface_elevated),
            faint: color(s.text_muted),
            bubble_own: color(s.message_outgoing),
            mention: color(s.mention),
            success: color(s.success),
            warning: color(s.warning),
            info: color(s.info),
            dark,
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
        sender_ink(self.avatar(id), self.dark)
    }

    /// The dot color for a contact's availability.
    pub fn presence(&self, presence: anemo_core::Presence) -> Hsla {
        use anemo_core::Presence;
        match presence {
            Presence::Online => self.success,
            Presence::Away => self.warning,
            Presence::Busy => self.destructive,
            Presence::Offline => self.muted_foreground,
        }
    }

    /// The color of the "read" ticks on an own message's bubble: the
    /// lavender accent, apart from the text color of the other ticks.
    pub fn read_receipt(&self) -> Hsla {
        self.secondary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inter_faces_resolve_without_system_fonts() -> anyhow::Result<()> {
        use gpui::{FontStyle, FontWeight, HeadlessAppContext, PlatformTextSystem as _};
        use std::sync::Arc;

        let fonts = Arc::new(gpui_wgpu::CosmicTextSystem::new_without_system_fonts(
            "IBM Plex Sans",
        ));
        let mut app =
            HeadlessAppContext::with_platform(fonts.clone(), Arc::new(crate::Assets), || Ok(None));
        let family = app.update(|cx| {
            crate::init(cx);
            Theme::global(cx).tokens.typography.sans
        });
        assert_eq!(family.as_str(), "Inter");
        for (weight, style) in [
            (FontWeight::NORMAL, FontStyle::Normal),
            (FontWeight::MEDIUM, FontStyle::Normal),
            (FontWeight::SEMIBOLD, FontStyle::Normal),
            (FontWeight::BOLD, FontStyle::Normal),
            (FontWeight::NORMAL, FontStyle::Italic),
            (FontWeight::BOLD, FontStyle::Italic),
        ] {
            let id = fonts.font_id(&gpui::Font {
                weight,
                style,
                ..gpui::font(family.clone())
            })?;
            assert_eq!(fonts.font_weight_and_style(id)?, (weight, style));
        }
        Ok(())
    }

    #[test]
    fn names_and_initials_remain_legible_across_hues() {
        for degree in 0..360 {
            for (dark, saturation, lightness, background) in [
                (true, 0.45, 0.42, color(DARK.message_incoming)),
                (false, 0.55, 0.55, color(LIGHT.message_incoming)),
            ] {
                let avatar = hsla(degree as f32 / 360., saturation, lightness, 1.);
                for (ink, fill) in [
                    (contrasting_ink(avatar), avatar),
                    (sender_ink(avatar, dark), background),
                ] {
                    let (a, b) = (luminance(ink), luminance(fill));
                    assert!(
                        (a.max(b) + 0.05) / (a.min(b) + 0.05) >= 4.5,
                        "{degree} dark={dark}"
                    );
                }
            }
        }
    }
}
