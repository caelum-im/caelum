//! Icons from the Lucide set, through gpui-icons.
//!
//! Text symbols such as "➤" depend on the platform's fonts, and Android's
//! text system has no fallback for them, so icons are SVG instead. Register
//! [`Assets`] with the application so GPUI can load them.

use gpui::{Hsla, Styled as _, Svg, px};

pub use gpui_icons::LucideAssetSource as Assets;
pub use gpui_icons::LucideIcon as Icon;

/// `icon` at `size` logical pixels in `color`. GPUI paints an SVG only in
/// the color set on the element itself, not an inherited one.
pub fn icon(icon: Icon, size: f32, color: Hsla) -> Svg {
    icon.element().size(px(size)).flex_none().text_color(color)
}

#[cfg(test)]
mod tests {
    use gpui::AssetSource as _;

    use super::*;

    #[test]
    fn the_icons_in_use_load() {
        for icon in [
            Icon::ArrowLeft,
            Icon::Hash,
            Icon::Lock,
            Icon::LogOut,
            Icon::Plus,
            Icon::Send,
            Icon::UserPlus,
            Icon::X,
        ] {
            let svg = Assets.load(icon.asset_path()).unwrap().unwrap();
            assert!(svg.starts_with(b"<svg"), "{icon}");
        }
    }
}
