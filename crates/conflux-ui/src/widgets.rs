//! Styled wrappers around gpui-base's unstyled controls.

use gpui::{
    App, ClickEvent, ElementId, Entity, Focusable as _, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, ParentElement as _, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_base::input::{Input, InputState, Textarea, TextareaState};
use gpui_base::{Button, InputBase};

use crate::icons::{self, Icon};
use crate::theme::Palette;

#[derive(Clone, Copy, PartialEq)]
pub enum ButtonKind {
    Primary,
    Secondary,
    Ghost,
    Danger,
}

/// A filled or ghost button with a text label.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    kind: ButtonKind,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let label = label.into();
    let (bg, fg, hover) = match kind {
        ButtonKind::Primary => (
            palette.primary,
            palette.primary_foreground,
            palette.primary.opacity(0.88),
        ),
        ButtonKind::Secondary => (palette.muted, palette.foreground, palette.accent),
        ButtonKind::Ghost => (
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
    let muted = palette.muted_foreground;
    Button::new(id)
        .accessibility_label(label.clone())
        .flex()
        .items_center()
        .justify_center()
        .px_3()
        .h(px(36.))
        .rounded(px(8.))
        .bg(bg)
        .text_color(fg)
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .styles(move |s| s.disabled(move |d| d.opacity(0.5).text_color(muted)))
        .on_click(on_click)
        .child(label)
}

/// A square button showing `icon` in the foreground color.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: Icon,
    accessibility: &'static str,
    palette: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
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
) -> Button {
    let hover = palette.accent;
    Button::new(id)
        .accessibility_label(accessibility)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(36.))
        .rounded(px(8.))
        .text_color(palette.foreground)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_click(on_click)
        .child(icons::icon(icon, icon_size, color))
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
    let label = label.into();
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    let ring = palette.ring;
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.muted_foreground)
                .child(label.clone()),
        )
        .child(
            InputBase::new(id)
                .accessibility_label(label)
                .focused(focused)
                .flex()
                .items_center()
                .h(px(40.))
                .px_3()
                .rounded(px(8.))
                .border_1()
                .border_color(palette.input)
                .bg(palette.background)
                .text_color(palette.foreground)
                .styles(move |s| s.focused(move |f| f.border_color(ring)))
                .child(Input::new(state)),
        )
}

/// The message composer frame.
pub fn composer_field(
    state: &Entity<TextareaState>,
    palette: &Palette,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    let ring = palette.ring;
    InputBase::new("composer")
        .accessibility_label("Message")
        .focused(focused)
        .flex_1()
        .min_w_0()
        .min_h(px(40.))
        .px_3()
        .py_2()
        .rounded(px(20.))
        .border_1()
        .border_color(palette.input)
        .bg(palette.background)
        .text_color(palette.foreground)
        .styles(move |s| s.focused(move |f| f.border_color(ring)))
        .child(
            div()
                .key_context(crate::keys::MULTI_LINE)
                .flex_1()
                .min_w_0()
                .child(Textarea::new(state)),
        )
}

/// A round avatar with initials.
pub fn avatar(seed: &str, name: &str, size: f32, palette: &Palette) -> impl IntoElement {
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
        .bg(palette.avatar(seed))
        .text_color(gpui::white())
        .when(size >= 40., |d| d.text_base())
        .when(size < 40., |d| d.text_sm())
        .font_weight(FontWeight::SEMIBOLD)
        .child(initials)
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

/// A small pill, e.g. for unread counts and protocol tags.
pub fn badge(text: impl Into<SharedString>, bg: Hsla, fg: Hsla) -> impl IntoElement {
    div()
        .flex_none()
        .px(px(6.))
        .min_w(px(20.))
        .h(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}
