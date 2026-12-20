//! Message text with its formatting: paragraphs, quotes and code blocks,
//! bold, italic, struck-through and code ranges, and links that open when
//! clicked.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use anemo_core::markup::{Block, BlockKind, Rich, Style};
use gpui::{
    App, Bounds, CursorStyle, Element, ElementId, FontStyle, FontWeight, GlobalElementId,
    HighlightStyle, Hitbox, HitboxBehavior, Hsla, InspectorElementId, LayoutId, MouseButton,
    MouseDownEvent, MouseUpEvent, ParentElement as _, Pixels, Point, SharedString,
    StrikethroughStyle, Styled as _, StyledText, UnderlineStyle, Window, div, px,
};

use crate::theme::Type as _;

/// Opens a link's address.
pub type LinkHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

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

/// `rich` as blocks one under another.
pub fn render(
    rich: &Rich,
    colors: RichColors,
    mono: SharedString,
    italic: bool,
    on_link: LinkHandler,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .min_w_0()
        .children(rich.blocks.iter().enumerate().map(|(ix, block)| {
            let text = LinkText::new(("block", ix), block, colors, italic, on_link.clone());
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
                    .text_size(px(13.))
                    .line_height(px(19.)),
            }
        }))
}

/// One block's text, styled, selectable on desktops, with clickable links.
pub struct LinkText {
    id: ElementId,
    text: SharedString,
    styled: StyledText,
    links: Vec<(Range<usize>, SharedString)>,
    on_link: LinkHandler,
}

impl LinkText {
    fn new(
        id: impl Into<ElementId>,
        block: &Block,
        colors: RichColors,
        italic: bool,
        on_link: LinkHandler,
    ) -> Self {
        let text: SharedString = block.text.clone().into();
        let mut highlights = highlights(block, colors);
        if italic {
            if highlights.is_empty() {
                highlights.push((0..text.len(), HighlightStyle::default()));
            }
            for (_, style) in &mut highlights {
                style.font_style = Some(FontStyle::Italic);
            }
        }
        let links = block
            .spans
            .iter()
            .filter_map(|s| match &s.style {
                Style::Link(url) => Some((s.range.clone(), url.clone().into())),
                _ => None,
            })
            .collect();
        Self {
            id: id.into(),
            styled: StyledText::new(text.clone()).with_highlights(highlights),
            text,
            links,
            on_link,
        }
    }
}

/// The spans of `block` as highlights that do not overlap, as
/// [`StyledText`] needs: each piece between two span edges gets the styles
/// of every span over it.
fn highlights(block: &Block, colors: RichColors) -> Vec<(Range<usize>, HighlightStyle)> {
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
                // Among words a custom emoji shows as its `:shortcode:`, as
                // GPUI lays out text without pictures in it.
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
        LinkPrepaint { links }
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
        let links: Vec<SharedString> = self.links.iter().map(|(_, url)| url.clone()).collect();
        let on_link = self.on_link.clone();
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
                on_link(&links[ix], window, cx);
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

    use gpui::{
        AppContext as _, Context, InteractiveElement as _, IntoElement, Modifiers, Render,
        StatefulInteractiveElement as _, TestAppContext, VisualTestContext, point,
    };

    /// A message bubble whose text has a link in it.
    struct Bubble {
        clicked: Rc<Cell<bool>>,
        opened: Rc<RefCell<Option<String>>>,
    }

    impl Render for Bubble {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicked = self.clicked.clone();
            let opened = self.opened.clone();
            let colors = RichColors {
                text: gpui::black(),
                link: gpui::blue(),
                code: gpui::black(),
            };
            div()
                .id("bubble")
                .w(px(400.))
                .on_click(crate::widgets::on_text_click(move |_, _, _| {
                    clicked.set(true)
                }))
                .child(render(
                    &Rich::plain("go https://example.org/a/long/page now"),
                    colors,
                    "Mono".into(),
                    false,
                    Rc::new(move |url, _, _| *opened.borrow_mut() = Some(url.to_owned())),
                ))
        }
    }

    #[gpui::test]
    fn a_link_opens_instead_of_the_bubble_actions(cx: &mut TestAppContext) {
        cx.update(gpui_base::init);
        let clicked = Rc::new(Cell::new(false));
        let opened = Rc::new(RefCell::new(None));
        let window = cx.add_window(|window, cx| {
            let bubble = Bubble {
                clicked: clicked.clone(),
                opened: opened.clone(),
            };
            gpui_base::Root::new(cx.new(|_| bubble), window, cx)
        });
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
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

    use anemo_core::markup::Span;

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
        let colors = RichColors {
            text: gpui::black(),
            link: gpui::black(),
            code: gpui::black(),
        };
        let pieces: Vec<_> = highlights(&block, colors)
            .into_iter()
            .map(|(r, s)| (r, s.font_weight.is_some(), s.font_style.is_some()))
            .collect();
        assert_eq!(
            pieces,
            vec![(0..3, true, false), (3..5, true, true), (5..8, false, true)]
        );
    }
}
