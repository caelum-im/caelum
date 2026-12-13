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

/// Give desktop selections focus so Copy reaches Root even when the composer
/// has its own selection.
pub fn selectable(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    let cell = div().id(id);
    #[cfg(target_os = "android")]
    {
        cell.child(text.into())
    }
    #[cfg(not(target_os = "android"))]
    {
        use gpui::StatefulInteractiveElement as _;
        cell.focusable()
            .cursor_text()
            .child(gpui_base::SelectableText::new("text", text))
    }
}

/// A drag inside a bubble must not also open its actions.
pub fn on_text_click(
    listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) {
    move |event, window, cx| {
        if !gpui_base::TextSelection::has_selection(window, cx) {
            listener(event, window, cx);
        }
    }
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
        .child(div().flex_1().min_w_0().child(Textarea::new(state)))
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

/// A round avatar: the picture when there is one, else initials.
pub fn avatar_or_image(
    image: Option<std::sync::Arc<gpui::Image>>,
    seed: &str,
    name: &str,
    size: f32,
    palette: &Palette,
) -> gpui::AnyElement {
    use gpui::StyledImage as _;
    match image {
        Some(image) => gpui::img(image)
            .flex_none()
            .size(px(size))
            .rounded_full()
            .object_fit(gpui::ObjectFit::Cover)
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

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;
    use gpui::{
        AppContext as _, Context, Modifiers, MouseButton, Render, StatefulInteractiveElement as _,
        TestAppContext, VisualTestContext, point,
    };
    use std::{cell::Cell, rc::Rc};

    struct Bubble(Rc<Cell<bool>>);

    impl Render for Bubble {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicked = self.0.clone();
            div()
                .id("bubble")
                .on_click(on_text_click(move |_, _, _| clicked.set(true)))
                .child(selectable("body", "alpha beta").w(px(240.)).h(px(32.)))
        }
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
        let start = point(px(14.), px(18.));
        let end = point(px(210.), px(18.));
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
    fn drag_copies_text_and_click_still_opens_actions(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let clicked = Rc::new(Cell::new(false));
        let window = cx.add_window(|window, cx| {
            gpui_base::Root::new(cx.new(|_| Bubble(clicked.clone())), window, cx)
        });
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
        assert!(!clicked.get());
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-c"
        });
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("alpha beta")
        );
        cx.simulate_click(start, Modifiers::default());
        assert!(clicked.get());
    }
}
