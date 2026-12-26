// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Where things go. What stands at a content's edge, what a finger reaches
//! and the containers that repeat take their distances from here, so that no
//! caller has to remember them. The distances themselves are in
//! [`crate::theme::space`]; `scripts/check-layout.py` finds what is laid out
//! by hand instead.

use gpui::{Div, ParentElement as _, Pixels, Styled, div};

use crate::theme::{Palette, space};
use crate::zoom::px;

/// Whether controls make room for a finger.
pub fn touch_screen() -> bool {
    #[cfg(any(test, feature = "demo"))]
    if simulated::on() {
        return true;
    }
    cfg!(target_os = "android")
}

/// Android's control sizes on the desktop, for tests and screenshots.
#[cfg(any(test, feature = "demo"))]
pub mod simulated {
    use std::cell::Cell;

    thread_local! {
        static TOUCH: Cell<bool> = const { Cell::new(false) };
    }

    pub fn on() -> bool {
        TOUCH.get()
    }

    /// Lays out what this thread draws from now on as for a touch screen.
    pub fn set_touch(on: bool) {
        TOUCH.set(on);
    }
}

/// The side of a control that is `desktop` large with a pointer, and at
/// least a finger's size on touch screens. It is as large to see, too: for
/// chips and other small shapes, see [`crate::motion::HoverFade::tap_height`].
pub fn target_size(desktop: f32) -> Pixels {
    px(if touch_screen() {
        desktop.max(space::TOUCH)
    } else {
        desktop
    })
}

/// How far past a shape `visible` high a finger still reaches it, above and
/// below.
pub fn reach(visible: f32) -> Pixels {
    (target_size(visible) - px(visible)) / 2.
}

/// How far apart rows of controls `visible` high are, so that what a finger
/// reaches of one row ends where the next begins.
pub fn row_gap(visible: f32, desktop: f32) -> Pixels {
    px(desktop).max(reach(visible) * 2.)
}

/// The padding beside an icon button `size` large at a pane's edge, for its
/// icon to stand in the column all of them share, whatever their size.
pub fn icon_inset(size: Pixels) -> Pixels {
    px(space::ICON_COLUMN) - size / 2.
}

/// [`icon_inset`] of an icon button of the usual size.
pub fn button_inset() -> Pixels {
    icon_inset(target_size(space::ICON_BUTTON))
}

/// Moves what stands first or last in a row to the content's edge, by what
/// can be seen of it: a button's icon or words, not the box around them
/// that only shows under the pointer.
pub trait Edge: Styled + Sized {
    /// An icon button that ends its row, in the column of the one that
    /// closes the pane.
    fn icon_at_end(self) -> Self {
        self.icon_box_at_end(target_size(space::ICON_BUTTON))
    }

    /// [`Self::icon_at_end`] for an icon button of another `size`.
    fn icon_box_at_end(self, size: Pixels) -> Self {
        self.mr(icon_inset(size) - px(space::GUTTER))
    }

    /// An icon button that takes the room of its icon alone, as an icon
    /// that is no button does.
    fn icon_flush(self, size: Pixels, icon: f32) -> Self {
        self.mx((px(icon) - size) / 2.)
    }

    /// Chips without a fill or an outline that start their row.
    fn chip_words_at_start(self) -> Self {
        self.ml(px(-space::CHIP_PADDING))
    }

    /// The same, ending it.
    fn chip_words_at_end(self) -> Self {
        self.mr(px(-space::CHIP_PADDING))
    }

    /// Rows whose fill shows only under the pointer, and then reaches past
    /// the content on both sides.
    fn fill_past_edges(self) -> Self {
        self.mx(px(-space::CHIP_PADDING))
    }

    /// A ghost button that starts its row, by its words.
    fn button_words_at_start(self) -> Self {
        self.ml(px(-space::BUTTON_PADDING))
    }

    /// The same, ending it.
    fn button_words_at_end(self) -> Self {
        self.mr(px(-space::BUTTON_PADDING))
    }
}

impl<E: Styled> Edge for E {}

/// Holds chips that show their shape, filled or outlined: the first one's
/// is on the content's edge.
pub fn chip_row() -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_x(px(space::CHIP_GAP))
        .gap_y(row_gap(space::CHIP, space::CHIP_GAP))
}

/// Holds chips that are words until the pointer is on them: the words are on
/// the content's edge.
pub fn word_chip_row() -> Div {
    chip_row().chip_words_at_start()
}

/// The strip at a pane's top with its title.
pub fn header() -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(space::HEADER))
        .border_b_1()
}

/// The strip over a list that took the pane's place: a button back, then
/// what is listed.
pub fn sub_header(palette: &Palette) -> Div {
    header()
        .pl(button_inset())
        .pr(px(space::GUTTER))
        .border_color(palette.border)
}

/// The strip under a header about what goes on elsewhere, such as a call or
/// a voice message: a mark, what it is and what can be done.
pub fn slot_bar(palette: &Palette) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap_3()
        .w_full()
        .h(px(space::HEADER).max(target_size(40.)))
        .px_3()
        .border_b_1()
        .border_color(palette.border)
}

/// A form in the sidebar, whose own edge is that of its rows' fill: the
/// fields start where the labels of the list do.
pub fn sidebar_form() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_2()
        .px(px(space::GUTTER - space::SIDEBAR_INSET))
}

/// What a form says beside its control, or a value. All are as high as a
/// field, whatever the control.
pub fn form_row() -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .min_h(target_size(space::FIELD))
}

/// The card a message shows a file, a place or a link in.
pub fn attachment_card<E: Styled>(card: E, palette: &Palette) -> E {
    card.my_1()
        .flex()
        .gap_3()
        .max_w(px(space::CARD_WIDTH))
        .p_3()
        .rounded(px(space::CARD_RADIUS))
        .border_1()
        .border_color(palette.border)
        .bg(palette.field)
}

/// The tile at the start of an [`attachment_card`] that shows its kind.
pub fn card_tile(icon: gpui::Svg, palette: &Palette) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(36.))
        .rounded(px(space::CARD_RADIUS))
        .bg(palette.muted)
        .child(icon)
}
