// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Zooming the whole interface, as a browser zooms a page.
//!
//! The UI sizes everything in its own [`px`], which is GPUI's logical pixel
//! times the zoom factor, and GPUI's rem (which gpui-base's widgets use)
//! follows the same factor. Lengths that come from the platform, such as
//! the safe-area insets, the keyboard and the window, are real pixels and
//! go through [`gpui::px`] instead.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{App, Pixels, WeakEntity, Window};

use crate::state::ChatState;

gpui::actions!(
    caelum,
    [
        /// Make everything larger.
        ZoomIn,
        /// Make everything smaller.
        ZoomOut,
        /// Show everything at its normal size.
        ResetZoom,
    ]
);

/// The zoom levels the shortcuts step through, as browsers offer them.
const LEVELS: [f32; 13] = [
    0.5, 0.67, 0.75, 0.8, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 2.5, 3.,
];

/// GPUI's rem at the normal size.
const REM: f32 = 16.;

/// The factor, as the bits of an `f32`.
static FACTOR: AtomicU32 = AtomicU32::new(0x3F80_0000); // 1.0

/// How much larger than normal everything is drawn.
pub fn factor() -> f32 {
    f32::from_bits(FACTOR.load(Ordering::Relaxed))
}

/// Sets the factor, kept to the range the shortcuts reach. Returns whether
/// it changed.
pub fn set_factor(factor: f32) -> bool {
    let factor = if factor.is_finite() {
        factor.clamp(LEVELS[0], LEVELS[LEVELS.len() - 1])
    } else {
        1.
    };
    FACTOR.swap(factor.to_bits(), Ordering::Relaxed) != factor.to_bits()
}

/// The next level up (`step` 1) or down (`step` -1) from `factor`, or the
/// normal size for `step` 0.
pub fn step(factor: f32, step: i32) -> f32 {
    match step.signum() {
        0 => 1.,
        1 => LEVELS
            .iter()
            .copied()
            .find(|&level| level > factor + 0.001)
            .unwrap_or(LEVELS[LEVELS.len() - 1]),
        _ => LEVELS
            .iter()
            .rev()
            .copied()
            .find(|&level| level < factor - 0.001)
            .unwrap_or(LEVELS[0]),
    }
}

/// Makes everything one level larger or smaller, as [`step`] says, and
/// keeps the level in `chat`'s display settings.
pub(crate) fn change(step: i32, chat: &gpui::Entity<ChatState>, cx: &mut App) {
    let factor = self::step(factor(), step);
    if set_factor(factor) {
        chat.update(cx, |chat, _| chat.save_zoom(factor));
        cx.refresh_windows();
    }
}

/// Handles the zoom shortcuts in every window, focused or not, keeping the
/// level in `chat`'s display settings.
pub(crate) fn handle_actions(chat: WeakEntity<ChatState>, cx: &mut App) {
    let zoom = move |step: i32| {
        let chat = chat.clone();
        move |cx: &mut App| {
            if let Some(chat) = chat.upgrade() {
                change(step, &chat, cx);
            }
        }
    };
    let zoom_in = zoom(1);
    cx.on_action(move |_: &ZoomIn, cx| zoom_in(cx));
    let zoom_out = zoom(-1);
    cx.on_action(move |_: &ZoomOut, cx| zoom_out(cx));
    let reset = zoom(0);
    cx.on_action(move |_: &ResetZoom, cx| reset(cx));
}

/// `value` UI pixels: logical pixels at the current zoom.
pub fn px(value: f32) -> Pixels {
    gpui::px(value * factor())
}

/// The window's width in UI pixels, for choosing a layout.
pub fn viewport_width(window: &Window) -> f32 {
    f32::from(window.viewport_size().width) / factor()
}

/// Gives the window the rem that matches the zoom, for gpui-base's widgets
/// and GPUI's own rem-based styles. The root view calls this as it renders,
/// before anything is laid out.
pub fn apply_rem(window: &mut Window) {
    let rem = gpui::px(REM * factor());
    if window.rem_size() != rem {
        window.set_rem_size(rem);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_through_the_levels() {
        assert_eq!(step(1., 1), 1.1);
        assert_eq!(step(1., -1), 0.9);
        assert_eq!(step(3., 1), 3.);
        assert_eq!(step(0.5, -1), 0.5);
        assert_eq!(step(1.75, 0), 1.);
        // Between two levels, as a hand-edited file may leave it.
        assert_eq!(step(1.3, 1), 1.5);
        assert_eq!(step(1.3, -1), 1.25);
    }
}
