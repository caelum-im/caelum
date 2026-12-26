// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Message text with its formatting: paragraphs, quotes and code blocks,
//! bold, italic, struck-through and code ranges, links that open when
//! clicked, and custom emoji among the words.

use std::cell::Cell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use crate::zoom::px;
use caelum_core::markup::{Block, BlockKind, Rich, Style};
use gpui::{
    AnyElement, App, AvailableSpace, Bounds, CursorStyle, Element, ElementId, FontStyle,
    FontWeight, GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, Hsla, InspectorElementId,
    IntoElement as _, LayoutId, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement as _,
    Pixels, Point, SharedString, StrikethroughStyle, Styled as _, StyledText, UnderlineStyle,
    Window, div, point, size,
};

use crate::images::Picture;
use crate::theme::{EMOTICON_FAMILY, Type as _};

/// Opens a link's address.
pub type LinkHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Shows a message's hidden text.
pub type RevealHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// What clicking in a message's text calls.
#[derive(Clone)]
pub struct Clicks {
    pub link: LinkHandler,
    /// Where there is one, spoilers stay hidden until it is called.
    pub reveal: Option<RevealHandler>,
}

/// What clicking part of a text does.
#[derive(Clone)]
enum Target {
    Link(SharedString),
    /// Hidden text: shows it.
    Reveal,
}

/// The loaded pictures of custom emoji, by key.
pub type Pictures = HashMap<String, Picture>;

/// How formatted text looks inside a bubble.
#[derive(Clone, Copy)]
pub struct RichColors {
    /// The bubble's text.
    pub text: Hsla,
    pub link: Hsla,
    /// Behind code.
    pub code: Hsla,
}

/// Selecting text across a message works on desktops; Android has its own
/// way of copying a message.
const SELECTABLE: bool = cfg!(not(target_os = "android"));

/// `rich` as blocks one under another. Custom emoji whose picture is in
/// `pictures` show as that picture. The blocks are at `order` and after among
/// the texts a selection takes in (see
/// [`selectable_in_order`](crate::widgets::selectable_in_order)).
pub fn render(
    rich: &Rich,
    colors: RichColors,
    mono: SharedString,
    italic: bool,
    mut clicks: Clicks,
    pictures: &Pictures,
    order: u64,
) -> gpui::Div {
    let hidden = clicks
        .reveal
        .is_some()
        .then(|| rich.has_spoilers().then(|| rich.with_hidden_spoilers()))
        .flatten();
    clicks.reveal = clicks.reveal.filter(|_| hidden.is_some());
    let rich = hidden.as_ref().unwrap_or(rich);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .children(rich.blocks.iter().enumerate().map(|(ix, block)| {
            let text = LinkText::new(
                ("block", ix),
                block,
                colors,
                italic,
                clicks.clone(),
                pictures,
            )
            .in_order(order + ix as u64);
            let cell = div().min_w_0().cursor_text().child(text);
            match block.kind {
                BlockKind::Paragraph => cell,
                BlockKind::Heading => cell.t_name().font_weight(FontWeight::BOLD),
                BlockKind::Quote => cell
                    .pl_2()
                    .border_l_2()
                    .border_color(colors.text.opacity(0.45))
                    .opacity(0.9),
                BlockKind::Code => cell
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .bg(colors.code)
                    .font_family(mono.clone())
                    // layout: the code font is wider than the text's
                    .text_size(px(13.))
                    .line_height(px(19.)),
            }
        }))
}

/// The custom emoji of `block` to show as pictures: those whose picture has
/// come and whose text is a `:shortcode:` that the emoticon font makes room
/// for. The others stay words.
fn emoticons(block: &Block, pictures: &Pictures) -> Vec<(Range<usize>, Picture)> {
    if block.kind == BlockKind::Code {
        return Vec::new();
    }
    let mut found: Vec<_> = block
        .spans
        .iter()
        .filter_map(|span| {
            let Style::Emoticon(key) = &span.style else {
                return None;
            };
            let name = block
                .text
                .get(span.range.clone())?
                .strip_prefix(':')?
                .strip_suffix(':')?;
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_graphic() && b != b':') {
                return None;
            }
            Some((span.range.clone(), pictures.get(key)?.clone()))
        })
        .collect();
    found.sort_by_key(|(range, _)| range.start);
    found.dedup_by(|later, kept| later.0.start < kept.0.end);
    found
}

/// One block's text, styled, selectable on desktops, with clickable links
/// and custom emoji among its words.
///
/// GPUI lays out text without pictures in it, so a custom emoji keeps its
/// `:shortcode:` as text, drawn in a font of nothing that makes room for the
/// picture, and the picture is painted there. Selecting and copying it gives
/// the shortcode, as in other clients.
pub struct LinkText {
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    links: Vec<(Range<usize>, Target)>,
    emoticons: Vec<(Range<usize>, Picture)>,
    clicks: Clicks,
    order: u64,
}

impl LinkText {
    fn new(
        id: impl Into<ElementId>,
        block: &Block,
        colors: RichColors,
        italic: bool,
        clicks: Clicks,
        pictures: &Pictures,
    ) -> Self {
        let text: SharedString = block.text.clone().into();
        let emoticons = emoticons(block, pictures);
        let mut highlights = highlights(block, colors, clicks.reveal.is_some());
        if italic {
            if highlights.is_empty() {
                highlights.push((0..text.len(), HighlightStyle::default()));
            }
            for (_, style) in &mut highlights {
                style.font_style = Some(FontStyle::Italic);
            }
        }
        // A custom emoji's span edges make it pieces of its own, so its
        // color and font take in nothing else.
        for (range, style) in &mut highlights {
            if emoticons
                .iter()
                .any(|(emoticon, _)| emoticon.start <= range.start && range.end <= emoticon.end)
            {
                style.color = Some(gpui::transparent_black());
            }
        }
        let family: SharedString = EMOTICON_FAMILY.into();
        let fonts: Vec<_> = emoticons
            .iter()
            .map(|(range, _)| (range.clone(), family.clone()))
            .collect();
        let links = block
            .spans
            .iter()
            .filter_map(|s| match &s.style {
                Style::Link(url) => Some((s.range.clone(), Target::Link(url.clone().into()))),
                Style::Spoiler if clicks.reveal.is_some() => {
                    Some((s.range.clone(), Target::Reveal))
                }
                _ => None,
            })
            .collect();
        Self {
            id: id.into(),
            styled: StyledText::new(text.clone())
                .with_highlights(highlights)
                .with_font_family_overrides(fonts),
            text,
            links,
            emoticons,
            clicks,
            order: 0,
        }
    }

    /// Sets where the text is among the texts a selection takes in.
    fn in_order(mut self, order: u64) -> Self {
        self.order = order;
        self
    }
}

/// The spans of `block` as highlights that do not overlap, as
/// [`StyledText`] needs: each piece between two span edges gets the styles
/// of every span over it. Hidden spoilers are bars of the text's color.
fn highlights(
    block: &Block,
    colors: RichColors,
    hidden: bool,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut edges: Vec<usize> = block
        .spans
        .iter()
        .flat_map(|s| [s.range.start, s.range.end])
        .filter(|&i| i <= block.text.len() && block.text.is_char_boundary(i))
        .collect();
    edges.sort_unstable();
    edges.dedup();
    let mut out = Vec::new();
    for pair in edges.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        let mut style = HighlightStyle::default();
        let mut any = false;
        for span in block
            .spans
            .iter()
            .filter(|s| s.range.start <= start && end <= s.range.end)
        {
            any = true;
            match &span.style {
                Style::Bold => style.font_weight = Some(FontWeight::BOLD),
                Style::Italic => style.font_style = Some(FontStyle::Italic),
                Style::Strike => {
                    style.strikethrough = Some(StrikethroughStyle {
                        thickness: px(1.),
                        color: Some(colors.text),
                    })
                }
                Style::Code => style.background_color = Some(colors.code),
                Style::Spoiler if hidden => {
                    style.color = Some(gpui::transparent_black());
                    style.background_color = Some(colors.text.opacity(0.7));
                }
                Style::Spoiler => style.background_color = Some(colors.code),
                // See `LinkText`.
                Style::Emoticon(_) => {}
                Style::Link(_) => {
                    style.color = Some(colors.link);
                    style.underline = Some(UnderlineStyle {
                        thickness: px(1.),
                        color: Some(colors.link),
                        wavy: false,
                    });
                }
            }
        }
        if any {
            out.push((start..end, style));
        }
    }
    out
}

/// What a block keeps between frames.
#[derive(Clone)]
pub struct TextState {
    selection: Option<gpui_base::TextSelectionHandle>,
    /// The link a press began on, to open when it ends on it too.
    pressed: Rc<Cell<Option<usize>>>,
}

struct Retained {
    state: TextState,
    _refresh: Option<gpui::Subscription>,
}

pub struct LinkPrepaint {
    links: Vec<(Hitbox, usize)>,
    pictures: Vec<AnyElement>,
}

impl Element for LinkText {
    type RequestLayoutState = TextState;
    type PrepaintState = LinkPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let state = window.with_element_state(
            global_id.expect("LinkText has an id"),
            |retained: Option<Retained>, window| {
                let retained = retained.unwrap_or_else(|| {
                    let (selection, refresh) = if SELECTABLE {
                        let handle = gpui_base::TextSelectionHandle::new(self.text.clone(), cx);
                        // A drag changes the selection without a frame of its own.
                        let refresh = handle.refresh_window_on_change(window, cx);
                        (Some(handle), Some(refresh))
                    } else {
                        (None, None)
                    };
                    Retained {
                        state: TextState {
                            selection,
                            pressed: Rc::default(),
                        },
                        _refresh: refresh,
                    }
                });
                (retained.state.clone(), retained)
            },
        );
        if let Some(handle) = &state.selection {
            handle.set_fallback_copy_text(self.text.to_string(), cx);
        }
        let (layout_id, ()) = self
            .styled
            .request_layout(global_id, inspector_id, window, cx);
        (layout_id, state)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.styled
            .prepaint(global_id, inspector_id, bounds, &mut (), window, cx);
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        if let Some(handle) = &state.selection {
            let registration = gpui_base::TextSelectionRegistration::new(hitbox, bounds)
                .with_document_order(self.order)
                .with_text_bounds(vec![bounds])
                .with_rendered_element(handle, window, cx);
            handle.register(registration, window, cx);
        }
        let layout = self.styled.layout().clone();
        let mut links = Vec::new();
        for (ix, (range, _)) in self.links.iter().enumerate() {
            let (Some(start), Some(end)) = (
                layout.position_for_index(range.start),
                layout.position_for_index(range.end),
            ) else {
                continue;
            };
            for rect in line_rects(start, end, layout.bounds(), layout.line_height()) {
                links.push((window.insert_hitbox(rect, HitboxBehavior::Normal), ix));
            }
        }
        let line_height = layout.line_height();
        let mut pictures = Vec::new();
        for (range, picture) in &self.emoticons {
            let (Some(start), Some(end)) = (
                layout.position_for_index(range.start),
                layout.position_for_index(range.end),
            ) else {
                continue;
            };
            // Nothing inside a shortcode lets the line break there.
            if start.y != end.y {
                continue;
            }
            let room = end.x - start.x;
            let side = room.min(line_height);
            if side <= Pixels::ZERO {
                continue;
            }
            let origin = point(
                start.x + (room - side) / 2.,
                start.y + (line_height - side) / 2.,
            );
            let mut element = picture
                .clone()
                .contain(
                    f32::from(side) / crate::zoom::factor(),
                    f32::from(side) / crate::zoom::factor(),
                )
                .into_any_element();
            let space = size(
                AvailableSpace::Definite(side),
                AvailableSpace::Definite(side),
            );
            element.prepaint_as_root(origin, space, window, cx);
            pictures.push(element);
        }
        LinkPrepaint { links, pictures }
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled.layout().clone();
        if let Some(handle) = &state.selection {
            let projection = handle.update_runs(
                &[gpui_base::TextSelectionRun::new(
                    self.text.clone(),
                    layout.clone(),
                    bounds,
                )],
                cx,
            );
            let color = gpui_base::Theme::global(cx).tokens.colors.selection;
            for range in projection.ranges().iter().flatten().cloned() {
                if let (Some(start), Some(end)) = (
                    layout.position_for_index(range.start),
                    layout.position_for_index(range.end),
                ) {
                    for rect in line_rects(start, end, layout.bounds(), layout.line_height()) {
                        window.paint_quad(gpui::fill(rect, color));
                    }
                }
            }
        }
        self.styled.paint(
            global_id,
            inspector_id,
            bounds,
            &mut (),
            &mut (),
            window,
            cx,
        );
        for picture in &mut prepaint.pictures {
            picture.paint(window, cx);
        }

        if prepaint.links.is_empty() {
            return;
        }
        for (hitbox, _) in &prepaint.links {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
        let hovered = {
            let links = prepaint.links.clone();
            move |window: &Window| {
                links
                    .iter()
                    .find(|(hitbox, _)| hitbox.is_hovered(window))
                    .map(|(_, ix)| *ix)
            }
        };
        let pressed = state.pressed.clone();
        window.on_mouse_event({
            let hovered = hovered.clone();
            move |event: &MouseDownEvent, phase, window, _| {
                if phase.bubble() && event.button == MouseButton::Left {
                    pressed.set(hovered(window));
                }
            }
        });
        let pressed = state.pressed.clone();
        let links: Vec<Target> = self.links.iter().map(|(_, to)| to.clone()).collect();
        let clicks = self.clicks.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if !phase.bubble() || event.button != MouseButton::Left {
                return;
            }
            let Some(ix) = pressed.take() else {
                return;
            };
            if hovered(window) == Some(ix) && !gpui_base::TextSelection::has_selection(window, cx) {
                // The bubble around the text must not also open its actions.
                cx.stop_propagation();
                match (&links[ix], &clicks.reveal) {
                    (Target::Link(url), _) => (clicks.link)(url, window, cx),
                    (Target::Reveal, Some(reveal)) => reveal(window, cx),
                    (Target::Reveal, None) => {}
                }
            }
        });
    }
}

/// The rectangles text from `start` to `end` covers, one for each line.
fn line_rects(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Bounds<Pixels>> {
    if start.y == end.y {
        return vec![Bounds::from_corners(
            start,
            Point::new(end.x, end.y + line_height),
        )];
    }
    let mut rects = vec![Bounds::from_corners(
        start,
        Point::new(bounds.right(), start.y + line_height),
    )];
    if end.y > start.y + line_height {
        rects.push(Bounds::from_corners(
            Point::new(bounds.left(), start.y + line_height),
            Point::new(bounds.right(), end.y),
        ));
    }
    rects.push(Bounds::from_corners(
        Point::new(bounds.left(), end.y),
        Point::new(end.x, end.y + line_height),
    ));
    rects
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    use caelum_core::markup::Span;
    use gpui::{
        AppContext as _, Context, InteractiveElement as _, IntoElement, Modifiers, Render,
        StatefulInteractiveElement as _, TestAppContext, VisualTestContext, point,
    };

    fn colors() -> RichColors {
        RichColors {
            text: gpui::black(),
            link: gpui::blue(),
            code: gpui::black(),
        }
    }

    /// A message bubble with `rich` in it.
    struct Bubble {
        rich: Rich,
        pictures: Pictures,
        clicked: Rc<Cell<bool>>,
        opened: Rc<RefCell<Option<String>>>,
        revealed: Rc<Cell<bool>>,
    }

    impl Render for Bubble {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicked = self.clicked.clone();
            let opened = self.opened.clone();
            let revealed = self.revealed.clone();
            let hide = (!revealed.get())
                .then(|| Rc::new(move |_: &mut Window, _: &mut App| revealed.set(true)) as _);
            div()
                .id("bubble")
                .w(px(400.))
                .on_click(move |_, _, _| clicked.set(true))
                .child(render(
                    &self.rich,
                    colors(),
                    "Mono".into(),
                    false,
                    Clicks {
                        link: Rc::new(move |url, _, _| *opened.borrow_mut() = Some(url.to_owned())),
                        reveal: hide,
                    },
                    &self.pictures,
                    0,
                ))
        }
    }

    struct Opened {
        cx: VisualTestContext,
        clicked: Rc<Cell<bool>>,
        opened: Rc<RefCell<Option<String>>>,
        revealed: Rc<Cell<bool>>,
    }

    fn open(rich: Rich, pictures: Pictures, cx: &mut TestAppContext) -> Opened {
        cx.update(gpui_base::init);
        let clicked = Rc::new(Cell::new(false));
        let opened = Rc::new(RefCell::new(None));
        let revealed = Rc::new(Cell::new(false));
        let window = cx.add_window(|window, cx| {
            let bubble = Bubble {
                rich,
                pictures,
                clicked: clicked.clone(),
                opened: opened.clone(),
                revealed: revealed.clone(),
            };
            gpui_base::Root::new(cx.new(|_| bubble), window, cx)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        Opened {
            cx,
            clicked,
            opened,
            revealed,
        }
    }

    /// Drags from `from` to `to` and gives what copying would.
    fn drag(cx: &mut VisualTestContext, from: (f32, f32), to: (f32, f32)) -> String {
        let px = gpui::px;
        let (from, to) = (point(px(from.0), px(from.1)), point(px(to.0), px(to.1)));
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        cx.update(gpui_base::TextSelection::selected_text)
    }

    #[gpui::test]
    fn a_link_opens_instead_of_a_click_on_the_bubble(cx: &mut TestAppContext) {
        let rich = Rich::plain("go https://example.org/a/long/page now");
        let Opened {
            mut cx,
            clicked,
            opened,
            ..
        } = open(rich, Pictures::default(), cx);
        // Inside the link.
        cx.simulate_click(point(px(90.), px(8.)), Modifiers::default());
        assert_eq!(
            opened.borrow().as_deref(),
            Some("https://example.org/a/long/page")
        );
        assert!(!clicked.get());
        // On "go", before it: the bubble's own click.
        *opened.borrow_mut() = None;
        cx.simulate_click(point(px(2.), px(8.)), Modifiers::default());
        assert!(clicked.get());
        assert!(opened.borrow().is_none());
    }

    #[gpui::test]
    fn a_spoiler_shows_when_clicked_and_not_before(cx: &mut TestAppContext) {
        let secret = "https://example.org/a/long/page";
        let mut rich = Rich::plain(&format!("go {secret} now"));
        rich.blocks[0].spans.push(Span {
            range: 3..3 + secret.len(),
            style: Style::Spoiler,
        });
        let Opened {
            mut cx,
            clicked,
            opened,
            revealed,
        } = open(rich, Pictures::default(), cx);
        // Selecting it gives nothing away.
        let copied = drag(&mut cx, (1., 8.), (399., 300.));
        assert_eq!(copied, format!("go {} now", "•".repeat(secret.len())));
        cx.simulate_click(point(px(390.), px(200.)), Modifiers::default());
        clicked.set(false);
        // The link inside does not open while it is hidden.
        cx.simulate_click(point(px(60.), px(8.)), Modifiers::default());
        assert!(revealed.get());
        assert!(opened.borrow().is_none());
        assert!(!clicked.get());
        cx.update(|window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        });
        cx.simulate_click(point(px(60.), px(8.)), Modifiers::default());
        assert_eq!(opened.borrow().as_deref(), Some(secret));
    }

    const WAVE: &str = "mxc://example.org/wave";

    fn picture() -> Picture {
        let bytes = include_bytes!("../../caelum-image/tests/images/two.png");
        Picture::new(
            imagesize::ImageType::Png,
            std::sync::Arc::new(bytes.to_vec()),
        )
    }

    /// "hi :wave: https://example.org/a/long/page", its emoji pictured.
    fn waving() -> (Rich, Pictures) {
        let mut rich = Rich::plain("hi :wave: https://example.org/a/long/page");
        rich.blocks[0].spans.push(Span {
            range: 3..9,
            style: Style::Emoticon(WAVE.into()),
        });
        (rich, Pictures::from([(WAVE.to_owned(), picture())]))
    }

    #[gpui::test]
    fn a_link_beside_custom_emoji_opens_instead_of_the_bubble_actions(cx: &mut TestAppContext) {
        let (rich, pictures) = waving();
        let Opened {
            mut cx,
            clicked,
            opened,
            ..
        } = open(rich, pictures, cx);
        cx.simulate_click(point(px(150.), px(8.)), Modifiers::default());
        assert_eq!(
            opened.borrow().as_deref(),
            Some("https://example.org/a/long/page")
        );
        assert!(!clicked.get());
    }

    /// Messages as the timeline shows them: each under its sender's name.
    struct Timeline(Vec<(&'static str, Rich)>, Pictures);

    impl Render for Timeline {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let messages = self.0.iter().enumerate().map(|(ix, (name, rich))| {
                let order = crate::app::message_order(ix);
                div()
                    .id(("message", ix))
                    .flex()
                    .flex_col()
                    .child(crate::widgets::selectable_in_order(
                        "name",
                        *name,
                        order + 1,
                    ))
                    .child(render(
                        rich,
                        colors(),
                        "Mono".into(),
                        false,
                        Clicks {
                            link: Rc::new(|_, _, _| {}),
                            reveal: None,
                        },
                        &self.1,
                        order + 2,
                    ))
            });
            div().w(px(400.)).flex().flex_col().children(messages)
        }
    }

    #[gpui::test]
    fn copying_messages_keeps_their_order_and_emoji_shortcodes(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let (waving, pictures) = waving();
        let mut first = Rich::plain("first");
        first.blocks.extend(waving.blocks);
        let messages = vec![("Ana", first), ("Kofi", Rich::plain("last"))];
        let window = cx.add_window(|window, cx| {
            gpui_base::Root::new(cx.new(|_| Timeline(messages, pictures)), window, cx)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        assert_eq!(
            drag(&mut cx, (1., 8.), (399., 300.)),
            "Ana\nfirst\nhi :wave: https://example.org/a/long/page\nKofi\nlast"
        );
    }

    #[test]
    fn only_loaded_custom_emoji_with_a_shortcode_become_pictures() {
        let text = ":ok: :wave: :gone: blob :a:b: :: :ünï: `:ok:`";
        let mut block = Block::new(BlockKind::Paragraph, text);
        for (name, key) in [
            (":ok:", WAVE),
            (":wave:", WAVE),
            // Not loaded.
            (":gone:", "mxc://example.org/gone"),
            // Not a shortcode.
            ("blob", WAVE),
            (":a:b:", WAVE),
            ("::", WAVE),
            (":ünï:", WAVE),
        ] {
            let at = text.find(name).unwrap();
            block.spans.push(Span {
                range: at..at + name.len(),
                style: Style::Emoticon(key.into()),
            });
        }
        let pictures = Pictures::from([(WAVE.to_owned(), picture())]);
        let found: Vec<_> = emoticons(&block, &pictures)
            .into_iter()
            .map(|(range, _)| &text[range])
            .collect();
        assert_eq!(found, [":ok:", ":wave:"]);
        // Code shows its text as it is.
        block.kind = BlockKind::Code;
        assert!(emoticons(&block, &pictures).is_empty());
    }

    #[test]
    fn overlapping_spans_become_pieces_with_both_styles() {
        let mut block = Block::new(BlockKind::Paragraph, "ab cd ef");
        block.spans = vec![
            Span {
                range: 0..5,
                style: Style::Bold,
            },
            Span {
                range: 3..8,
                style: Style::Italic,
            },
        ];
        let pieces: Vec<_> = highlights(&block, colors(), false)
            .into_iter()
            .map(|(r, s)| (r, s.font_weight.is_some(), s.font_style.is_some()))
            .collect();
        assert_eq!(
            pieces,
            vec![(0..3, true, false), (3..5, true, true), (5..8, false, true)]
        );
    }
}
