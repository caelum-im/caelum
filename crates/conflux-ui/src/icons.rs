//! Line icons, drawn as SVG and built into the binary.
//!
//! Text symbols such as "➤" depend on the platform's fonts, and Android's
//! text system has no fallback for them, so icons are SVG instead. Register
//! [`Assets`] with the application so GPUI can load them.

use std::borrow::Cow;

use gpui::{AssetSource, Hsla, SharedString, Styled as _, Svg, px, svg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Back,
    Close,
    Hash,
    Lock,
    Plus,
    Send,
    SignOut,
}

impl Icon {
    const ALL: [Icon; 7] = [
        Icon::Back,
        Icon::Close,
        Icon::Hash,
        Icon::Lock,
        Icon::Plus,
        Icon::Send,
        Icon::SignOut,
    ];

    fn path(self) -> &'static str {
        match self {
            Icon::Back => "icons/back.svg",
            Icon::Close => "icons/close.svg",
            Icon::Hash => "icons/hash.svg",
            Icon::Lock => "icons/lock.svg",
            Icon::Plus => "icons/plus.svg",
            Icon::Send => "icons/send.svg",
            Icon::SignOut => "icons/sign-out.svg",
        }
    }

    fn bytes(self) -> &'static [u8] {
        match self {
            Icon::Back => include_bytes!("../assets/icons/back.svg"),
            Icon::Close => include_bytes!("../assets/icons/close.svg"),
            Icon::Hash => include_bytes!("../assets/icons/hash.svg"),
            Icon::Lock => include_bytes!("../assets/icons/lock.svg"),
            Icon::Plus => include_bytes!("../assets/icons/plus.svg"),
            Icon::Send => include_bytes!("../assets/icons/send.svg"),
            Icon::SignOut => include_bytes!("../assets/icons/sign-out.svg"),
        }
    }
}

/// `icon` at `size` logical pixels in `color`. GPUI paints an SVG only in
/// the color set on the element itself, not an inherited one.
pub fn icon(icon: Icon, size: f32, color: Hsla) -> Svg {
    svg()
        .path(icon.path())
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// The icons, for `Application::with_assets`.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        Ok(Icon::ALL
            .into_iter()
            .find(|icon| icon.path() == path)
            .map(|icon| Cow::Borrowed(icon.bytes())))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(Icon::ALL
            .into_iter()
            .map(Icon::path)
            .filter(|p| p.starts_with(path))
            .map(SharedString::from)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_loads_and_is_svg() {
        for icon in Icon::ALL {
            let bytes = Assets.load(icon.path()).unwrap().unwrap();
            assert!(bytes.starts_with(b"<svg"), "{icon:?}");
            // Parses as GPUI will parse it.
            usvg::Tree::from_data(&bytes, &usvg::Options::default())
                .unwrap_or_else(|e| panic!("{icon:?}: {e}"));
        }
        assert_eq!(Assets.list("icons/").unwrap().len(), Icon::ALL.len());
        assert!(Assets.load("icons/missing.svg").unwrap().is_none());
    }
}
