// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Styled wrappers around gpui-base's unstyled controls.

use std::ops::Range;
use std::rc::Rc;

use crate::magnifier::Loupe;
use crate::zoom::px;
use gpui::{
    AnyElement, App, ClickEvent, ElementId, Entity, Focusable as _, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, LongPressEvent, ParentElement as _, Pixels, SharedString,
    Styled as _, TouchDragEvent, TouchPhase, Window, div, prelude::FluentBuilder as _,
};
use gpui_base::input::{Input, InputBaseState, InputModeKind, InputState, Textarea, TextareaState};
use gpui_base::{InputBase, SelectionEdge};

/// The color of the ring around the control that has keyboard focus, as the
/// theme last set it.
static FOCUS_RING: std::sync::RwLock<Option<(Hsla, Hsla)>> = std::sync::RwLock::new(None);

/// Sets the focus ring for the controls built from now on: a 2px gap in
/// the surface color, then 2px of the ring color.
pub fn set_focus_ring(gap: Hsla, color: Hsla) {
    if let Ok(mut ring) = FOCUS_RING.write() {
        *ring = Some((gap, color));
    }
}

/// [`gpui_base::Button`] with a ring that shows when it has focus from the
/// keyboard (Tab), so the user can see where Enter or Space will act. A
/// shadow rather than a border, so focus does not move the layout.
pub struct Button;

impl Button {
    #[allow(clippy::new_ret_no_self)]
    pub fn new(id: impl Into<ElementId>) -> gpui_base::Button {
        use gpui::InteractiveElement as _;
        let ring = FOCUS_RING.read().ok().and_then(|r| *r);
        // Tests find where a button is by its id.
        #[cfg(test)]
        let button = {
            let id = id.into();
            let name = id.to_string();
            gpui_base::Button::new(id).debug_selector(|| name)
        };
        #[cfg(not(test))]
        let button = gpui_base::Button::new(id);
        match ring {
            Some((gap, color)) => button.focus_visible(move |style| {
                let ring = |color, spread| gpui::BoxShadow {
                    color,
                    offset: gpui::point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(spread),
                    inset: false,
                };
                style.shadow(vec![ring(gap, 2.), ring(color, 4.)])
            }),
            None => button,
        }
    }
}

use crate::icons::{self, Icon};
use crate::layout::Edge as _;
pub use crate::layout::{button_inset, target_size};
use crate::motion::{HoverFade, HoverFadeExt as _};
use crate::theme::{Palette, Type as _, space};

#[derive(Clone, Copy, PartialEq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Ghost,
    /// Ghost with a hairline border, for a second choice on a tinted strip.
    Outline,
    Danger,
}

/// The least width of the button that submits the field beside it, so that
/// fields under each other end at one edge whatever their buttons say.
pub const FIELD_ACTION_WIDTH: f32 = 76.;

/// Where a button was last drawn, for its menu to open beside it. Put
/// [`Self::mark`] in the button and read [`Self::bounds`] as it is clicked.
#[derive(Clone, Default)]
pub struct Anchor(Rc<std::cell::Cell<gpui::Bounds<gpui::Pixels>>>);

impl Anchor {
    pub fn bounds(&self) -> gpui::Bounds<gpui::Pixels> {
        self.0.get()
    }

    pub fn mark(&self) -> impl IntoElement {
        let bounds = self.0.clone();
        gpui::canvas(move |at, _, _| bounds.set(at), |_, _, _, _| {})
            .absolute()
            .inset_0()
    }
}

/// A filled or ghost button with a text label.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> HoverFade<gpui_base::Button> {
    let label = label.into();
    button_frame(id, label.clone(), kind, palette, on_click).child(label)
}

/// A [`button`] without its label, for what goes in it.
fn button_frame(
    id: impl Into<ElementId>,
    label: SharedString,
    kind: ButtonKind,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> HoverFade<gpui_base::Button> {
    let (bg, fg, hover) = match kind {
        ButtonKind::Primary => (
            palette.primary,
            palette.primary_foreground,
            palette.primary_hover,
        ),
        ButtonKind::Secondary => (palette.muted, palette.foreground, palette.fill_selected),
        ButtonKind::Ghost => (
            gpui::transparent_black(),
            palette.foreground,
            palette.accent,
        ),
        ButtonKind::Outline => (
            gpui::transparent_black(),
            palette.foreground,
            palette.accent,
        ),
        ButtonKind::Danger => (
            palette.destructive,
            palette.destructive_foreground,
            palette.destructive.opacity(0.88),
        ),
    };
    let border = palette.border_strong;
    let muted = palette.disabled;
    let press = (kind == ButtonKind::Primary).then_some(palette.primary_pressed);
    let fade = Button::new(id)
        .accessibility_label(label.clone())
        .flex()
        .items_center()
        .justify_center()
        .px_3()
        .h(target_size(space::FIELD))
        .rounded(px(8.))
        .text_color(fg)
        .t_body()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .styles(move |s| s.disabled(move |d| d.text_color(muted)))
        .when(kind == ButtonKind::Outline, |d| {
            d.border_1().border_color(border)
        })
        .on_click(on_click)
        .hover_fade(bg, hover);
    match press {
        Some(press) => fade.press(press),
        None => fade,
    }
}

/// A square button showing `icon` in the foreground color.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: Icon,
    accessibility: &'static str,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> HoverFade<gpui_base::Button> {
    icon_button_in(
        id,
        icon,
        18.,
        palette.foreground,
        accessibility,
        palette,
        on_click,
    )
}

/// [`icon_button`] with the icon's size and color given.
pub fn icon_button_in(
    id: impl Into<ElementId>,
    icon: Icon,
    icon_size: f32,
    color: Hsla,
    accessibility: &'static str,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> HoverFade<gpui_base::Button> {
    let hover = palette.accent;
    with_tooltip(
        Button::new(id)
            .accessibility_label(accessibility)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(target_size(space::ICON_BUTTON))
            .rounded(px(8.))
            .text_color(palette.foreground)
            .cursor_pointer()
            .on_click(on_click)
            .child(icons::icon(icon, icon_size, color))
            .hover_fade(gpui::transparent_black(), hover),
        accessibility,
    )
}

/// The label a pointer resting on a control shows.
#[cfg(not(target_os = "android"))]
struct TooltipText(SharedString);

#[cfg(not(target_os = "android"))]
impl gpui::Render for TooltipText {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let palette = Palette::get(cx);
        div()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .bg(palette.foreground)
            .text_color(palette.background)
            .t_small()
            .font_weight(FontWeight::MEDIUM)
            .shadow(palette.popover_shadow())
            .child(self.0.clone())
    }
}

/// Shows `label` when the pointer rests on `element`. Touch screens have
/// no pointer to rest, so Android goes without.
pub fn with_tooltip<E: gpui::StatefulInteractiveElement>(
    element: E,
    label: impl Into<SharedString>,
) -> E {
    #[cfg(target_os = "android")]
    {
        let _ = label;
        element
    }
    #[cfg(not(target_os = "android"))]
    {
        use gpui::AppContext as _;
        let label = label.into();
        element.tooltip(move |_, cx| cx.new(|_| TooltipText(label.clone())).into())
    }
}

/// What choosing a [`MenuItem`] does.
pub type MenuAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// One choice in a [`menu`].
pub enum MenuItem {
    Action {
        id: SharedString,
        icon: Icon,
        label: SharedString,
        /// Destroys or signs out: shown in the destructive color.
        danger: bool,
        on_click: MenuAction,
    },
    /// One of several to pick from, with a check mark on the one picked.
    Choice {
        id: SharedString,
        label: SharedString,
        on: bool,
        on_click: MenuAction,
    },
    /// A thin line between groups of choices.
    Separator,
    /// Anything else, such as an account to switch to.
    Element(AnyElement),
}

impl MenuItem {
    pub fn action(
        id: impl Into<SharedString>,
        icon: Icon,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::Action {
            id: id.into(),
            icon,
            label: label.into(),
            danger: false,
            on_click: Rc::new(on_click),
        }
    }

    pub fn danger(
        id: impl Into<SharedString>,
        icon: Icon,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        match Self::action(id, icon, label, on_click) {
            Self::Action {
                id,
                icon,
                label,
                on_click,
                ..
            } => Self::Action {
                id,
                icon,
                label,
                danger: true,
                on_click,
            },
            other => other,
        }
    }

    pub fn choice(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        on: bool,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self::Choice {
            id: id.into(),
            label: label.into(),
            on,
            on_click: Rc::new(on_click),
        }
    }
}

/// A floating list of choices. The caller places it and closes it.
pub fn menu(items: Vec<MenuItem>, palette: &Palette) -> gpui::Stateful<gpui::Div> {
    let hover = palette.accent;
    let row = |id: SharedString, label: &SharedString, on_click: MenuAction| {
        Button::new(ElementId::Name(id))
            .accessibility_label(label.clone())
            .flex()
            .justify_start()
            .items_center()
            .gap_2()
            .px_2()
            .h(target_size(32.))
            .flex_none()
            .rounded(px(6.))
            .cursor_pointer()
            .hover_fade(gpui::transparent_black(), hover)
            .t_name()
            .on_click(move |_, window, cx| on_click(window, cx))
    };
    let mut list = div()
        .id("menu")
        .flex()
        .flex_col()
        .min_w(px(220.))
        .max_w(px(320.))
        .p_1()
        .rounded(px(10.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.elevated)
        .shadow(palette.popover_shadow())
        .occlude();
    for item in items {
        list = match item {
            MenuItem::Action {
                id,
                icon,
                label,
                danger,
                on_click,
            } => {
                let color = if danger {
                    palette.destructive
                } else {
                    palette.foreground
                };
                list.child(
                    row(id, &label, on_click)
                        .text_color(color)
                        .child(icons::icon(
                            icon,
                            16.,
                            if danger {
                                palette.destructive
                            } else {
                                palette.muted_foreground
                            },
                        ))
                        .child(div().min_w_0().truncate().child(label)),
                )
            }
            MenuItem::Choice {
                id,
                label,
                on,
                on_click,
            } => list.child(
                row(id, &label, on_click)
                    .selected(on)
                    .text_color(palette.foreground)
                    // As wide as the icons of the choices around it.
                    .child(
                        div()
                            .flex_none()
                            .size(px(16.))
                            .children(on.then(|| icons::icon(Icon::Check, 16., palette.brand))),
                    )
                    .child(div().min_w_0().truncate().child(label)),
            ),
            MenuItem::Separator => {
                list.child(div().flex_none().mx_1().my_1().h(px(1.)).bg(palette.border))
            }
            MenuItem::Element(element) => list.child(element),
        };
    }
    list
}

/// How a [`notice`] reads: news, something to act on, or a warning.
#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    Info,
    Action,
    Warning,
}

/// A strip under a header: an icon, what happened, and what can be done.
pub fn notice(
    tone: Tone,
    icon: Icon,
    text: impl Into<SharedString>,
    actions: Vec<AnyElement>,
    palette: &Palette,
) -> gpui::Div {
    let (wash, mark) = match tone {
        Tone::Info => (palette.field, palette.muted_foreground),
        Tone::Action => (palette.accent_subtle, palette.brand),
        Tone::Warning => (palette.warning_subtle, palette.warning),
    };
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .gap_y_2()
        .px_4()
        .py_2()
        .flex_none()
        .border_b_1()
        .border_color(palette.border)
        .bg(wash)
        .child(
            div()
                .flex()
                .items_start()
                .gap_3()
                .flex_1()
                .min_w(px(220.))
                .child(icons::icon(icon, 18., mark).flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .t_small()
                        .text_color(palette.foreground)
                        .child(text.into()),
                ),
        )
        .when(!actions.is_empty(), |d| {
            d.child(div().flex().flex_none().gap_2().ml_auto().children(actions))
        })
}

/// What an empty pane says: a mark, a heading, a line of help and what to
/// do next.
pub fn empty_state(
    icon: Icon,
    title: impl Into<SharedString>,
    text: impl Into<SharedString>,
    actions: Vec<AnyElement>,
    palette: &Palette,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap_3()
        .w_full()
        .max_w(px(360.))
        .px_6()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(48.))
                .mb_1()
                .rounded(px(12.))
                .bg(palette.muted)
                .child(icons::icon(icon, 22., palette.muted_foreground)),
        )
        .child(
            div()
                .w_full()
                .text_center()
                .t_title()
                .text_color(palette.foreground)
                .child(title.into()),
        )
        .child(
            div()
                .w_full()
                .text_center()
                .t_small()
                .text_color(palette.muted_foreground)
                .child(text.into()),
        )
        .when(!actions.is_empty(), |d| {
            d.child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap_2()
                    .pt_1()
                    .children(actions),
            )
        })
}

/// Give desktop selections focus so Copy reaches Root even when the composer
/// has its own selection.
pub fn selectable(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    selectable_in_order(id, text, 0)
}

/// [`selectable`] text at `order` among the texts a selection may take in,
/// which is the order they are copied in. Texts of the same order are
/// copied in any order.
pub fn selectable_in_order(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    order: u64,
) -> gpui::Stateful<gpui::Div> {
    let cell = div().id(id);
    #[cfg(target_os = "android")]
    {
        let _ = order;
        cell.child(text.into())
    }
    #[cfg(not(target_os = "android"))]
    {
        use gpui::StatefulInteractiveElement as _;
        cell.focusable()
            .cursor_text()
            .child(gpui_base::SelectableText::new("text", text).document_order(order))
    }
}

thread_local! {
    /// Where the focused [`text_field`] is, from its prepaint until a
    /// [`KeepInView`] around it reads it.
    static FOCUSED_FIELD: std::cell::Cell<Option<gpui::Bounds<gpui::Pixels>>> =
        const { std::cell::Cell::new(None) };
}

/// Covers a focused text field, which must be `relative`, to note where it
/// is for a [`KeepInView`] around it.
fn note_focused_field() -> impl IntoElement {
    gpui::canvas(
        |bounds, _, _| FOCUSED_FIELD.with(|field| field.set(Some(bounds))),
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// Keeps the focused [`text_field`] of a scrolling panel in view above the
/// on-screen keyboard. Android does not count the keyboard as a window
/// inset, so GPUI's own reveal of a focused field never sees it.
///
/// Give the panel's scroll container [`Self::handle`] with `track_scroll`,
/// put [`Self::start`] first in it and [`Self::apply`] last, and pad the
/// panel by the keyboard's height. The field is scrolled to whenever the
/// keyboard's height changes, and left alone in between, so the panel still
/// scrolls by hand.
#[derive(Clone, Default)]
pub struct KeepInView {
    pub handle: gpui::ScrollHandle,
    /// The keyboard height the field was last brought into view for.
    shown_for: Rc<std::cell::Cell<Option<f32>>>,
}

impl KeepInView {
    /// Forgets fields outside the container. Goes before every row.
    pub fn start(&self) -> impl IntoElement {
        gpui::canvas(
            |_, _, _| FOCUSED_FIELD.with(|field| field.set(None)),
            |_, _, _, _| {},
        )
        .w_full()
        .h(gpui::px(0.))
    }

    /// Scrolls the container to its focused field when the keyboard's
    /// height is not the one it last did so for. Goes after every row.
    pub fn apply(&self, keyboard: f32) -> impl IntoElement {
        let (handle, shown_for) = (self.handle.clone(), self.shown_for.clone());
        gpui::canvas(
            move |_, window, _| {
                let Some(field) = FOCUSED_FIELD.with(|field| field.take()) else {
                    shown_for.set(None);
                    return;
                };
                if shown_for.replace(Some(keyboard)) == Some(keyboard) {
                    return;
                }
                let margin = gpui::px(12.);
                let view = handle.bounds();
                let offset = handle.offset();
                let shift = if field.bottom() + margin > view.bottom() {
                    view.bottom() - field.bottom() - margin
                } else if field.top() - margin < view.top() {
                    view.top() - field.top() + margin
                } else {
                    return;
                };
                let y = (offset.y + shift).clamp(-handle.max_offset().y, gpui::px(0.));
                if y != offset.y {
                    handle.set_offset(gpui::point(offset.x, y));
                    window.refresh();
                }
            },
            |_, _, _, _| {},
        )
        .w_full()
        .h(gpui::px(0.))
    }
}

type BuildRows = Box<dyn Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement>>;

/// Rows of one height that are part of something longer that scrolls: they
/// take the room of all `count`, but only those in sight are built, with
/// `build`. A list that scrolls by itself is a `v_virtual_list`.
pub fn rows_in_sight(
    count: usize,
    height: Pixels,
    gap: Pixels,
    build: impl Fn(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement> + 'static,
) -> RowsInSight {
    RowsInSight {
        count,
        height,
        gap,
        build: Box::new(build),
    }
}

/// See [`rows_in_sight`].
pub struct RowsInSight {
    count: usize,
    height: Pixels,
    gap: Pixels,
    build: BuildRows,
}

impl RowsInSight {
    /// The rows between `top` and `bottom`, measured from the first one's top.
    fn between(&self, top: Pixels, bottom: Pixels) -> Range<usize> {
        let step = self.height + self.gap;
        if bottom <= top || step <= gpui::px(0.) {
            return 0..0;
        }
        let first = ((top / step).floor().max(0.) as usize).min(self.count);
        let end = ((bottom / step).ceil().max(0.) as usize).min(self.count);
        first..end.max(first)
    }
}

impl gpui::Element for RowsInSight {
    type RequestLayoutState = ();
    type PrepaintState = Vec<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (gpui::LayoutId, ()) {
        let gaps = self.count.saturating_sub(1) as f32;
        let mut style = gpui::Style::default();
        style.size.width = gpui::relative(1.).into();
        style.size.height = (self.height * self.count as f32 + self.gap * gaps).into();
        style.flex_shrink = 0.;
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: gpui::Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let sight = window.content_mask().bounds;
        let range = self.between(sight.top() - bounds.top(), sight.bottom() - bounds.top());
        let first = range.start;
        let room = gpui::size(bounds.size.width, self.height).map(gpui::AvailableSpace::Definite);
        (self.build)(range, window, cx)
            .into_iter()
            .enumerate()
            .map(|(n, row)| {
                // The row keeps its margins inside something its width.
                let mut row = div()
                    .flex()
                    .flex_col()
                    .w(bounds.size.width)
                    .child(row)
                    .into_any_element();
                let y = (self.height + self.gap) * (first + n) as f32;
                row.layout_as_root(room, window, cx);
                row.prepaint_at(bounds.origin + gpui::point(gpui::px(0.), y), window, cx);
                row
            })
            .collect()
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<Pixels>,
        _: &mut (),
        rows: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for row in rows {
            row.paint(window, cx);
        }
    }
}

/// Calls `listener` with where a touch was held on the element this is put
/// in, which must be `relative`. It covers that element without taking
/// clicks, scrolls or hover from what is under it.
pub fn on_long_press(
    listener: impl Fn(gpui::Point<gpui::Pixels>, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let listener = Rc::new(listener);
    gpui::canvas(
        |bounds, window, _| window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let listener = listener.clone();
            window.on_mouse_event(move |event: &gpui::LongPressEvent, phase, window, cx| {
                if phase.bubble()
                    && event.phase == gpui::TouchPhase::Started
                    && !window.default_prevented()
                    && hitbox.is_hovered(window)
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    listener(event.position, window, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

/// Above and below a [`radio_row`]'s words.
const RADIO_PADDING: f32 = 6.;

/// Holds [`radio_row`]s. Their hover fill reaches past the content on every
/// side, so that the dots and the words are on its edges.
pub fn radio_list() -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .fill_past_edges()
        .my(px(-RADIO_PADDING))
}

/// One choice of a list to pick one from: a dot, its name and, unless
/// empty, what it means.
pub fn radio_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    meaning: impl Into<SharedString>,
    on: bool,
    palette: &Palette,
) -> HoverFade<gpui_base::Button> {
    let label = label.into();
    let meaning = meaning.into();
    let dot = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(18.))
        .rounded_full()
        .border_2()
        .border_color(if on { palette.brand } else { palette.input })
        .when(on, |d| {
            d.child(div().size(px(8.)).rounded_full().bg(palette.brand))
        });
    Button::new(id)
        .accessibility_label(format!("{label}: {meaning}"))
        .role(gpui::Role::RadioButton)
        .selected(on)
        .flex()
        .items_center()
        .justify_start()
        .gap_3()
        .w_full()
        .px_2()
        .py(px(RADIO_PADDING))
        .rounded(px(8.))
        .cursor_pointer()
        .hover_fade(gpui::transparent_black(), palette.accent)
        .child(dot)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .t_small()
                        .text_color(palette.foreground)
                        .when(on, |d| d.font_weight(FontWeight::MEDIUM))
                        .child(label),
                )
                .when(!meaning.is_empty(), |d| {
                    d.child(
                        div()
                            .t_meta()
                            .text_color(palette.muted_foreground)
                            .child(meaning),
                    )
                }),
        )
}

/// The handles to drag the ends of a selection made by touch with. Put this
/// after the field itself, beside which it takes no room.
pub fn touch_handles<M: InputModeKind>(
    state: &Entity<InputBaseState<M>>,
    palette: &Palette,
) -> impl IntoElement + use<M> {
    let color = palette.brand;
    let laid_out = state.clone();
    let state = state.clone();
    gpui::canvas(
        move |_, window, cx| {
            crate::select_handles::prepare(color, window, cx);
            handle_targets(&laid_out, window, cx)
                .into_iter()
                .map(|(edge, bounds)| {
                    let hitbox = window.insert_hitbox(bounds, gpui::HitboxBehavior::BlockMouse);
                    (edge, hitbox)
                })
                .collect::<Vec<_>>()
        },
        move |_, hitboxes, window, cx| {
            // The field was painted by now, so its ends are this frame's.
            for (edge, end) in handle_ends(&state, window, cx) {
                let selection = state.read(cx).touch_selection();
                if !selection.is_some_and(|s| crate::magnifier::covered(&s, edge, window, cx)) {
                    crate::select_handles::paint(edge, end, color, window, cx);
                }
            }
            let loupe = Loupe::of(&state, window, cx);
            if let Some(loupe) = &loupe {
                let selection = state.read(cx).touch_selection();
                let scale = window.scale_factor();
                loupe.update(cx, |loupe, _| loupe.follow(selection, scale));
                magnify_long_press(&state, loupe, window);
            }
            let loupe = loupe.map(|loupe| loupe.downgrade());
            for (edge, hitbox) in hitboxes {
                let state = state.downgrade();
                let loupe = loupe.clone();
                window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
                    if phase.bubble()
                        && event.phase == TouchPhase::Started
                        && !window.default_prevented()
                        && hitbox.is_hovered(window)
                    {
                        window.prevent_default();
                        cx.stop_propagation();
                        let caret = state
                            .update(cx, |s, cx| {
                                s.begin_edge_drag(edge, event.position, cx);
                                s.touch_selection().map(|s| s.edge(edge).left())
                            })
                            .ok()
                            .flatten();
                        if let (Some(loupe), Some(caret)) = (&loupe, caret) {
                            loupe
                                .update(cx, |loupe, _| loupe.grab(event.position, caret))
                                .ok();
                        }
                    }
                });
            }
            // The finger may go anywhere, and past the other end. Without a
            // drag of this field's, these do nothing.
            let state = state.downgrade();
            window.on_mouse_event(move |event: &TouchDragEvent, phase, _, cx| {
                if phase.bubble() && event.phase != TouchPhase::Started {
                    let dragging = state
                        .update(cx, |s, cx| {
                            match event.phase {
                                TouchPhase::Moved => s.update_edge_drag(event.position, cx),
                                _ => s.end_edge_drag(cx),
                            }
                            // The magnifier follows even if the end stays.
                            let dragging =
                                s.touch_selection().is_some_and(|s| s.dragging().is_some());
                            if dragging {
                                cx.notify();
                            }
                            dragging
                        })
                        .unwrap_or(false);
                    if let Some(loupe) = &loupe {
                        loupe
                            .update(cx, |loupe, _| match dragging {
                                true => loupe.drag(event.position),
                                false => loupe.release(),
                            })
                            .ok();
                    }
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// Has `loupe` follow a finger that held the field's text and now selects
/// more of it. The field itself handles the event.
fn magnify_long_press<M: InputModeKind>(
    state: &Entity<InputBaseState<M>>,
    loupe: &Entity<Loupe>,
    window: &mut Window,
) {
    let (state, loupe) = (state.downgrade(), loupe.downgrade());
    window.on_mouse_event(move |event: &LongPressEvent, phase, window, cx| {
        let (true, Some(state)) = (phase.capture(), state.upgrade()) else {
            return;
        };
        if event.phase != TouchPhase::Moved {
            loupe.update(cx, |loupe, _| loupe.release()).ok();
        } else if window.has_long_press_capture(&state) {
            loupe
                .update(cx, |loupe, _| {
                    loupe.sweep(event.start_position, event.position)
                })
                .ok();
            state.update(cx, |_, cx| cx.notify());
        }
    });
}

/// The ends of a field's touch selection that get a handle: none while the
/// finger that made it is still down, when they would be in its way.
fn handle_ends<M: InputModeKind>(
    field: &Entity<InputBaseState<M>>,
    window: &Window,
    cx: &App,
) -> Vec<(SelectionEdge, gpui::Bounds<Pixels>)> {
    if window.has_long_press_capture(field) {
        return Vec::new();
    }
    let state = field.read(cx);
    state
        .touch_selection()
        .filter(|s| !s.is_empty() && state.focus_handle(cx).is_focused(window))
        .map(|s| {
            [SelectionEdge::Start, SelectionEdge::End]
                .into_iter()
                .filter(|edge| s.is_edge_visible(*edge))
                .map(|edge| (edge, s.edge(edge)))
                .collect()
        })
        .unwrap_or_default()
}

/// Where a finger takes each handle. Those of a short selection share the
/// room between them.
fn handle_targets<M: InputModeKind>(
    field: &Entity<InputBaseState<M>>,
    window: &Window,
    cx: &App,
) -> Vec<(SelectionEdge, gpui::Bounds<Pixels>)> {
    let ends = handle_ends(field, window, cx);
    let middle = match ends[..] {
        [(_, start), (_, end)] if start.top() == end.top() => {
            Some((start.left() + end.left()) / 2.)
        }
        _ => None,
    };
    ends.into_iter()
        .map(|(edge, end)| {
            let target = crate::select_handles::hit_bounds(edge, end, window, cx);
            let (mut left, mut right) = (target.left(), target.right());
            if let Some(middle) = middle {
                match edge {
                    SelectionEdge::Start => right = right.min(middle),
                    SelectionEdge::End => left = left.max(middle),
                }
            }
            let target = gpui::Bounds::from_corners(
                gpui::point(left, target.top()),
                gpui::point(right, target.bottom()),
            );
            (edge, target)
        })
        .collect()
}

/// A labelled single-line text field.
pub fn text_field(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    state: &Entity<InputState>,
    palette: &Palette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    text_field_with(id, label, state, None, false, palette, window, cx)
}

/// A labelled single-line text field with something at its end, such as a
/// button to show a password, outlined in the destructive color when what
/// it holds was refused.
#[allow(clippy::too_many_arguments)]
pub fn text_field_with(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    state: &Entity<InputState>,
    suffix: Option<AnyElement>,
    invalid: bool,
    palette: &Palette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let label = label.into();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .t_meta()
                .font_weight(FontWeight::MEDIUM)
                .text_color(if invalid {
                    palette.destructive
                } else {
                    palette.muted_foreground
                })
                .child(label.clone()),
        )
        .child(bare_text_field(
            id, label, state, suffix, invalid, palette, window, cx,
        ))
}

/// The field of [`text_field_with`] alone, for where its label stands
/// beside it.
#[allow(clippy::too_many_arguments)]
pub fn bare_text_field(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    state: &Entity<InputState>,
    suffix: Option<AnyElement>,
    invalid: bool,
    palette: &Palette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    let ring = if invalid {
        palette.destructive
    } else {
        palette.ring
    };
    div()
        .relative()
        .when(focused, |d| d.child(note_focused_field()))
        .child(
            InputBase::new(id)
                .accessibility_label(label.into())
                .focused(focused)
                .flex()
                .items_center()
                .gap_1()
                .h(target_size(36.))
                .pl_3()
                .when(suffix.is_some(), |d| d.pr_1())
                .when(suffix.is_none(), |d| d.pr_3())
                .rounded(px(8.))
                .border_1()
                .border_color(if invalid {
                    palette.destructive
                } else {
                    palette.input
                })
                .bg(palette.field)
                .text_color(palette.foreground)
                .t_body()
                .styles(move |s| s.focused(move |f| f.border_color(ring)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Input::new(state))
                        .child(touch_handles(state, palette)),
                )
                .children(suffix),
        )
}

/// A labelled text field of several lines.
pub fn text_area(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    state: &Entity<TextareaState>,
    palette: &Palette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let label = label.into();
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    let ring = palette.ring;
    div()
        .relative()
        .flex()
        .flex_col()
        .gap_1()
        .when(focused, |d| d.child(note_focused_field()))
        .child(
            div()
                .t_meta()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.muted_foreground)
                .child(label.clone()),
        )
        .child(
            InputBase::new(id)
                .accessibility_label(label)
                .focused(focused)
                .flex()
                .px_3()
                .py(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(palette.input)
                .bg(palette.field)
                .text_color(palette.foreground)
                .t_body()
                .styles(move |s| s.focused(move |f| f.border_color(ring)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(Textarea::new(state))
                        .child(touch_handles(state, palette)),
                ),
        )
}

/// A button with an icon before its label.
pub fn icon_label_button(
    id: impl Into<ElementId>,
    glyph: Icon,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> HoverFade<gpui_base::Button> {
    let label = label.into();
    let fg = match kind {
        ButtonKind::Primary => palette.primary_foreground,
        ButtonKind::Danger => palette.destructive_foreground,
        _ => palette.foreground,
    };
    button_frame(id, label.clone(), kind, palette, on_click)
        .gap_2()
        .child(icons::icon(glyph, 16., fg))
        .child(label)
}

/// The message composer frame.
pub fn composer_field(
    state: &Entity<TextareaState>,
    palette: &Palette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    InputBase::new("composer")
        .accessibility_label("Message")
        .focused(focused)
        .flex_1()
        .min_w_0()
        .min_h(px(28.))
        .py(px(4.))
        .t_body()
        .text_color(palette.foreground)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Textarea::new(state))
                .child(touch_handles(state, palette)),
        )
}

/// A round avatar with initials.
pub fn avatar(seed: &str, name: &str, size: f32, palette: &Palette) -> impl IntoElement {
    inked_avatar(name, size, palette.avatar(seed), palette.foreground)
}

/// Initials on a color the user chose, in black or white to read on it.
pub fn initials_avatar(name: &str, size: f32, fill: Hsla) -> impl IntoElement {
    inked_avatar(name, size, fill, crate::theme::contrasting_ink(fill))
}

fn inked_avatar(name: &str, size: f32, fill: Hsla, ink: Hsla) -> impl IntoElement {
    let initials: String = name
        .trim_start_matches(['@', '#', '!'])
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_else(|| "?".into());
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded_full()
        .bg(fill)
        .text_color(ink)
        // layout: the initials fill the picture, however large
        .text_size(px((size * 0.4).round().clamp(10., 18.)))
        .font_weight(FontWeight::MEDIUM)
        .child(initials)
}

/// A round avatar: the picture when there is one, else initials.
pub fn avatar_or_image(
    image: Option<crate::images::Picture>,
    seed: &str,
    name: &str,
    size: f32,
    palette: &Palette,
) -> gpui::AnyElement {
    match image {
        Some(image) => image
            .cover(size, size)
            .id(ElementId::Name(format!("avatar-{seed}").into()))
            .flex_none()
            .rounded_full()
            .into_any_element(),
        None => avatar(seed, name, size, palette).into_any_element(),
    }
}

/// A colored dot over the bottom-right of an avatar of `size`, for presence.
pub fn with_status_dot(
    avatar: impl IntoElement,
    size: f32,
    color: Option<Hsla>,
    ring: Hsla,
) -> impl IntoElement {
    let dot = (size * 0.32).max(10.);
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(avatar)
        .when_some(color, |d, color| {
            d.child(
                div()
                    .absolute()
                    .bottom(px(-1.))
                    .right(px(-1.))
                    .size(px(dot))
                    .rounded_full()
                    .border_2()
                    .border_color(ring)
                    .bg(color),
            )
        })
}

/// A pill naming what someone or something is, as tall as a [`badge`].
pub fn tag(text: impl Into<SharedString>, bg: Hsla, fg: Hsla) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(18.))
        .px_2()
        .rounded_full()
        .bg(bg)
        .t_meta()
        .text_color(fg)
        .child(text.into())
}

/// A small pill, e.g. for unread counts and protocol tags.
pub fn badge(text: impl Into<SharedString>, bg: Hsla, fg: Hsla) -> impl IntoElement {
    div()
        .flex_none()
        .px(px(5.))
        .min_w(px(18.))
        .h(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(9.))
        .bg(bg)
        .text_color(fg)
        .t_meta()
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;
    use gpui::{
        AppContext as _, Context, Modifiers, MouseButton, Render, StatefulInteractiveElement as _,
        TestAppContext, VisualTestContext, point,
    };

    struct Bubble;

    impl Render for Bubble {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .id("bubble")
                .child(selectable("body", "alpha beta").w(px(240.)).h(px(32.)))
        }
    }

    /// A short scrolling panel of fields, padded by a pretend keyboard.
    struct Panel {
        fields: Vec<Entity<InputState>>,
        keep: KeepInView,
        keyboard: f32,
    }

    impl Render for Panel {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = Palette::get(cx);
            div()
                .flex()
                .flex_col()
                .h(px(300.))
                .pb(px(self.keyboard))
                .child(
                    div()
                        .id("panel")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.keep.handle)
                        .child(self.keep.start())
                        .children(self.fields.iter().enumerate().map(|(i, field)| {
                            div().h(px(100.)).child(text_field(
                                ElementId::Name(format!("field-{i}").into()),
                                "Field",
                                field,
                                &palette,
                                window,
                                cx,
                            ))
                        }))
                        .child(self.keep.apply(self.keyboard)),
                )
        }
    }

    #[gpui::test]
    fn focused_field_is_kept_above_the_keyboard(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let mut panel = None;
        let window = cx.add_window(|window, cx| {
            let fields = (0..6)
                .map(|_| cx.new(|cx| InputState::new(window, cx)))
                .collect();
            let view = cx.new(|_| Panel {
                fields,
                keep: KeepInView::default(),
                keyboard: 0.,
            });
            panel = Some(view.clone());
            gpui_base::Root::new(view, window, cx)
        });
        let panel = panel.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let draw = |cx: &mut VisualTestContext| {
            for _ in 0..2 {
                cx.update(|window, cx| {
                    window.refresh();
                    let _ = window.draw(cx);
                });
            }
        };
        let offset = |cx: &mut VisualTestContext| {
            panel.read_with(cx, |panel, _| panel.keep.handle.offset().y)
        };
        draw(&mut cx);
        // The fourth field, below the panel's 300px, gets focus.
        cx.update(|window, cx| {
            let field = panel.read(cx).fields[3].clone();
            field.update(cx, |field, cx| field.focus(window, cx));
        });
        draw(&mut cx);
        let at_focus = offset(&mut cx);
        // Its bottom, with the margin, meets the panel's.
        assert!(
            at_focus < gpui::px(-50.),
            "scrolled to the field: {at_focus:?}"
        );
        // The keyboard takes the lower 150px: it scrolls on by as much.
        panel.update(&mut cx, |panel, _| panel.keyboard = 150.);
        draw(&mut cx);
        let with_keyboard = offset(&mut cx);
        assert_eq!(with_keyboard, at_focus - gpui::px(150.));
        // Scrolling by hand is left alone while the keyboard stays.
        panel.read_with(&cx, |panel, _| {
            panel
                .keep
                .handle
                .set_offset(gpui::point(gpui::px(0.), gpui::px(0.)))
        });
        draw(&mut cx);
        assert_eq!(offset(&mut cx), gpui::px(0.));
    }

    struct Composer(Entity<TextareaState>);

    impl Render for Composer {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .w(px(320.))
                .child(composer_field(&self.0, &Palette::get(cx), window, cx))
        }
    }

    #[gpui::test]
    fn handles_drag_the_ends_of_a_touch_selection(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let mut field = None;
        let window = cx.add_window(|window, cx| {
            let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6));
            input.update(cx, |input, cx| {
                input.set_value("alpha beta gamma", window, cx)
            });
            field = Some(input.clone());
            gpui_base::Root::new(cx.new(|_| Composer(input)), window, cx)
        });
        let input = field.unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        let draw = |cx: &mut VisualTestContext| {
            for _ in 0..2 {
                cx.update(|window, cx| {
                    window.refresh();
                    let _ = window.draw(cx);
                });
            }
        };
        draw(&mut cx);
        let magnified = Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = magnified.clone();
        let magnify: crate::magnifier::Magnify = Rc::new(move |at| seen.borrow_mut().push(at));
        cx.update(|_, cx| crate::magnifier::use_system(&magnify, cx));
        // Holds the first word.
        let start = point(px(10.), px(14.));
        for phase in [TouchPhase::Started, TouchPhase::Ended] {
            cx.simulate_event(gpui::LongPressEvent {
                phase,
                start_position: start,
                position: start,
            });
            draw(&mut cx);
        }
        let selected = |cx: &mut VisualTestContext| {
            input.read_with(cx, |input, _| input.selected_text().to_string())
        };
        assert_eq!(selected(&mut cx), "alpha");
        assert!(magnified.borrow().is_empty(), "the finger did not move");
        let end = input.read_with(&cx, |input, _| input.touch_selection().unwrap().end());
        // By the knob, below the line, to past the end of the text.
        let knob = point(end.left() + px(3.), end.bottom() + px(5.));
        let mut drag = |phase, to| {
            cx.simulate_event(TouchDragEvent {
                phase,
                start_position: knob,
                position: to,
            });
            draw(&mut cx);
        };
        let beyond = point(px(300.), knob.y);
        drag(TouchPhase::Started, knob);
        let at_start = magnified.borrow().last().copied().flatten().unwrap();
        drag(TouchPhase::Moved, beyond);
        let at_end = magnified.borrow().last().copied().flatten().unwrap();
        assert!(at_end.center.x > at_start.center.x);
        assert_eq!(at_end.center.y, at_start.center.y, "on the line");
        drag(TouchPhase::Ended, beyond);
        assert_eq!(magnified.borrow().last(), Some(&None), "closed");
        assert_eq!(selected(&mut cx), "alpha beta gamma");
        input.read_with(&cx, |input, _| {
            let selection = input.touch_selection().unwrap();
            assert!(selection.is_menu_open() && selection.dragging().is_none());
        });
    }

    #[gpui::test]
    fn drag_selects_in_composer(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let mut field = None;
        let window = cx.add_window(|window, cx| {
            let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6));
            input.update(cx, |input, cx| input.set_value("hello world", window, cx));
            field = Some(input.clone());
            gpui_base::Root::new(cx.new(|_| Composer(input)), window, cx)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        // The field has no padding of its own: the composer's box has it.
        let start = point(px(1.), px(14.));
        let end = point(px(210.), px(14.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        assert_eq!(
            field
                .unwrap()
                .read_with(&cx, |input, _| input.selected_value())
                .as_ref(),
            "hello world"
        );
    }

    #[gpui::test]
    fn drag_copies_text(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let window =
            cx.add_window(|window, cx| gpui_base::Root::new(cx.new(|_| Bubble), window, cx));
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let start = point(px(1.), px(10.));
        let end = point(px(220.), px(10.));
        cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        });
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("alpha beta")
        );
    }
}
