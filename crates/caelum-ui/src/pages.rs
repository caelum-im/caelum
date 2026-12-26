// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Settings in pages: the list of them beside the one that shows, in a
//! dialog, or on a phone a screen with the list, which each page takes the
//! place of.

use std::rc::Rc;

use gpui::{
    AnyElement, App, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};

use crate::PlatformHooks;
use crate::icons::{Icon, icon};
use crate::layout::{Edge as _, button_inset, header, target_size};
use crate::motion::HoverFadeExt as _;
use crate::theme::{Palette, Type as _, space};
use crate::widgets::{Button, KeepInView, icon_button};
use crate::zoom::px;

/// How wide the dialog is with the list beside a page, and with one page
/// alone.
const WIDTH: f32 = 760.;
const WIDTH_ALONE: f32 = 520.;
/// How high it is, where the window has the room: the same on every page.
const HEIGHT: f32 = 620.;
const LIST_WIDTH: f32 = 208.;
/// How round its corners are.
const CORNER: f32 = 12.;

/// A page in the list.
pub struct Entry<P> {
    pub page: P,
    pub label: &'static str,
    pub glyph: Icon,
}

/// Pages that belong together, under what they are about, if anything.
pub struct Group<P> {
    pub label: Option<SharedString>,
    pub entries: Vec<Entry<P>>,
}

type Pick<P> = Rc<dyn Fn(Option<P>, &mut Window, &mut App)>;
type Close = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct Pages<P> {
    /// What the ids of its elements start with.
    pub id: &'static str,
    pub title: SharedString,
    pub groups: Vec<Group<P>>,
    /// The page the user went to.
    pub chosen: Option<P>,
    pub narrow: bool,
    /// Goes to a page or, on a phone, back to the list.
    pub pick: Pick<P>,
    pub close: Close,
}

impl<P: Copy + PartialEq + 'static> Pages<P> {
    fn entries(&self) -> impl Iterator<Item = &Entry<P>> {
        self.groups.iter().flat_map(|group| &group.entries)
    }

    /// Whether there is but one page, which then needs no list.
    fn alone(&self) -> bool {
        self.entries().count() == 1
    }

    /// The page that shows: the chosen one or, where the list does not
    /// take its place, the first.
    pub fn shown(&self) -> Option<P> {
        let chosen = self.chosen.filter(|p| self.entries().any(|e| e.page == *p));
        let first = || self.entries().next().map(|e| e.page);
        match self.narrow && !self.alone() {
            true => chosen,
            false => chosen.or_else(first),
        }
    }

    fn row(&self, entry: &Entry<P>, on: bool, palette: &Palette) -> impl IntoElement + use<P> {
        let (page, pick) = (entry.page, self.pick.clone());
        let rest = if on {
            palette.fill_selected
        } else {
            gpui::transparent_black()
        };
        Button::new(gpui::ElementId::Name(
            format!("{}-page-{}", self.id, entry.label).into(),
        ))
        .accessibility_label(entry.label)
        .selected(on)
        .flex()
        .flex_none()
        .items_center()
        .justify_start()
        .gap_3()
        .w_full()
        .h(target_size(space::FIELD))
        .px_2()
        .rounded(px(6.))
        .t_name()
        .text_color(palette.foreground)
        .cursor_pointer()
        .on_click(move |_, window, cx| pick(Some(page), window, cx))
        .child(icon(entry.glyph, 18., palette.muted_foreground))
        .child(div().flex_1().min_w_0().truncate().child(entry.label))
        .when(self.narrow, |row| {
            row.child(icon(Icon::ChevronRight, 16., palette.faint))
        })
        .hover_fade(rest, if on { rest } else { palette.fill_hover })
    }

    fn list(&self, palette: &Palette) -> gpui::Stateful<gpui::Div> {
        let shown = self.shown();
        let groups = self.groups.iter().filter(|g| !g.entries.is_empty());
        div()
            .id(gpui::ElementId::Name(format!("{}-pages", self.id).into()))
            .flex()
            .flex_col()
            .gap_4()
            .p_2()
            .overflow_y_scroll()
            .children(groups.map(|group| {
                let rows = group
                    .entries
                    .iter()
                    .map(|e| self.row(e, shown == Some(e.page), palette));
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap(px(2.))
                    .children(group.label.clone().map(|label| {
                        div()
                            .px_2()
                            .pt_2()
                            .pb_1()
                            .truncate()
                            .t_meta()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.muted_foreground)
                            .child(label)
                    }))
                    .children(rows)
            }))
    }

    /// `content` builds the page that shows. `opened` runs from 0 to 1 as
    /// the dialog opens.
    pub fn render(
        self,
        hooks: &PlatformHooks,
        keep: &KeepInView,
        opened: f32,
        palette: &Palette,
        content: impl FnOnce(P) -> Vec<gpui::Div>,
    ) -> AnyElement {
        let shown = self.shown();
        let narrow = self.narrow;
        let alone = self.alone();
        // On a phone, the list is one step back from each page.
        let to_list = narrow && !alone && shown.is_some();
        let title = match self.entries().find(|e| shown == Some(e.page)) {
            Some(entry) if to_list => entry.label.into(),
            _ => self.title.clone(),
        };
        let (pick, close) = (self.pick.clone(), self.close.clone());
        let head = header()
            .border_color(palette.border)
            .map(|d| match narrow {
                true => d.px(button_inset()).gap_2(),
                false => d.px(px(space::GUTTER)),
            })
            .when(narrow, |d| {
                d.child(icon_button(
                    format!("{}-back", self.id),
                    Icon::ArrowLeft,
                    "Back",
                    palette,
                    move |_, window, cx| match to_list {
                        true => pick(None, window, cx),
                        false => close(window, cx),
                    },
                ))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .t_title()
                    .text_color(palette.foreground)
                    .child(title),
            )
            .when(!narrow, |d| {
                let close = self.close.clone();
                d.child(
                    icon_button(
                        format!("{}-close", self.id),
                        Icon::X,
                        "Close",
                        palette,
                        move |_, window, cx| close(window, cx),
                    )
                    .icon_at_end(),
                )
            });
        let page = shown.map(|page| {
            // Each page scrolls from its own top.
            div()
                .id(gpui::ElementId::Name(format!("{}-scroll", self.id).into()))
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&keep.handle)
                .child(keep.start())
                .children(
                    content(page)
                        .into_iter()
                        .enumerate()
                        // The header's line is above the first.
                        .map(|(ix, section)| section.when(ix == 0, |d| d.border_t_0())),
                )
                .child(div().h(px(24.)))
                .child(keep.apply(hooks.keyboard_height()))
        });
        let list = (!alone && !(narrow && shown.is_some())).then(|| {
            self.list(palette).map(|d| match narrow {
                true => d.flex_1().min_h_0(),
                false => d
                    .flex_none()
                    .w(px(LIST_WIDTH))
                    .h_full()
                    .border_r_1()
                    .border_color(palette.border)
                    .bg(palette.sidebar)
                    // In the card's corner, inside its border.
                    .rounded_bl(px(CORNER - 1.)),
            })
        });
        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .when(narrow, |d| d.flex_col())
            .children(list)
            .children(page);
        let card = div()
            .id(gpui::ElementId::Name(format!("{}-card", self.id).into()))
            .relative()
            .top(px(8. * (1. - opened)))
            .opacity(opened)
            .flex()
            .flex_col()
            .w_full()
            .overflow_hidden()
            .bg(palette.surface)
            // Clicks inside the card stay in it.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(head)
            .child(body)
            .map(|d| match narrow {
                true => d.h_full(),
                false => d
                    .max_w(px(if alone { WIDTH_ALONE } else { WIDTH }))
                    .max_h_full()
                    // Alone, it is as high as what it holds.
                    .when(!alone, |d| d.h(px(HEIGHT)))
                    .rounded(px(CORNER))
                    .border_1()
                    .border_color(palette.border)
                    .shadow_lg(),
            });
        let overlay = div()
            .id(gpui::ElementId::Name(format!("{}-overlay", self.id).into()))
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center();
        let close = self.close;
        hooks
            .pad_dialog(overlay, if narrow { 0. } else { 16. })
            .bg(match narrow {
                // It fills the screen, the system's bars included.
                true => palette.surface.opacity(opened),
                false => gpui::black().opacity(0.5 * opened),
            })
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, move |_, window, cx| {
                close(window, cx)
            })
            .child(card)
            .into_any_element()
    }
}

/// A titled part of a page, which a line sets apart from the one before.
pub fn section(title: impl Into<SharedString>, palette: &Palette) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .px(px(space::GUTTER))
        .py_4()
        .border_t_1()
        .border_color(palette.border)
        .child(
            div()
                .t_small()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.foreground)
                .child(title.into()),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages(narrow: bool, count: usize, chosen: Option<usize>) -> Pages<usize> {
        let entry = |page| Entry {
            page,
            label: "Page",
            glyph: Icon::Info,
        };
        Pages {
            id: "test",
            title: "Test".into(),
            groups: vec![Group {
                label: None,
                entries: (0..count).map(entry).collect(),
            }],
            chosen,
            narrow,
            pick: Rc::new(|_, _, _| {}),
            close: Rc::new(|_, _| {}),
        }
    }

    #[test]
    fn a_page_shows_beside_the_list_or_in_its_place() {
        assert_eq!(pages(false, 3, None).shown(), Some(0));
        assert_eq!(pages(false, 3, Some(2)).shown(), Some(2));
        assert_eq!(pages(true, 3, None).shown(), None, "the list");
        assert_eq!(pages(true, 3, Some(2)).shown(), Some(2));
        // One page alone needs no list to get to it.
        assert_eq!(pages(true, 1, None).shown(), Some(0));
        // A page that is not offered any more.
        assert_eq!(pages(false, 2, Some(5)).shown(), Some(0));
        assert_eq!(pages(true, 2, Some(5)).shown(), None);
    }
}
