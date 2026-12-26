// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! Motion shared across the UI: hover and press fades on controls, rows
//! that slide when the list reorders, and overlays that ease out as they
//! close. All of it settles at once when the system asks for reduced motion.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use web_time::Instant;

use crate::zoom::px;
use gpui::{
    AnyElement, App, Corners, Edges, Element, ElementId, GlobalElementId, Hsla, InspectorElementId,
    InteractiveElement, Interactivity, IntoElement, LayoutId, MouseButton, ParentElement, Pixels,
    StatefulInteractiveElement, StyleRefinement, Styled, Window,
};
use gpui_base::motion::{Presence, ReducedMotion, Transition, TransitionState};

/// How long a hover takes to show, and to fade when the pointer leaves.
const HOVER_IN: Duration = Duration::from_millis(100);
const HOVER_OUT: Duration = Duration::from_millis(160);
/// A press darkens faster than a hover, so a tap reads at once.
const PRESS: Duration = Duration::from_millis(60);
/// Rows of the conversation list moving to their new places.
const REORDER: Duration = Duration::from_millis(280);
/// A message arriving at the end of the timeline.
pub const ARRIVE: Duration = Duration::from_millis(220);

/// The ease most motion here uses, the tokens' `cubic-bezier(0.2, 0, 0,
/// 1)`: quick to start, gentle to land.
pub fn ease_out(t: f32) -> f32 {
    cubic_bezier(0.2, 0., 0., 1., t.clamp(0., 1.))
}

/// The y of a CSS cubic Bézier timing curve at x = `t`.
fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let bezier = |a: f32, b: f32, s: f32| {
        let r = 1. - s;
        3. * r * r * s * a + 3. * r * s * s * b + s * s * s
    };
    // Find the curve's parameter for x by bisection: x rises with it.
    let (mut lo, mut hi) = (0f32, 1f32);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.;
        if bezier(x1, x2, mid) < t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    bezier(y1, y2, (lo + hi) / 2.)
}

// ── hover and press ──────────────────────────────────────────────────────

/// Gives an element with an id a background that fades between `rest`,
/// `hover` and a deeper press color, where `.bg(rest).hover(|s| s.bg(hover))`
/// would switch at once.
pub trait HoverFadeExt: InteractiveElement + Styled + IntoElement + Sized + 'static {
    fn hover_fade(mut self, rest: Hsla, hover: Hsla) -> HoverFade<Self> {
        let id = self
            .interactivity()
            .element_id
            .clone()
            .expect("hover_fade needs an element with an id");
        HoverFade {
            id: ElementId::NamedChild(Arc::new(id), "hover-fade".into()),
            rest,
            hover,
            press: hover,
            disabled: false,
            reach: px(0.),
            shape: None,
            element: Some(self),
        }
        .colors(rest, hover)
    }
}

impl<E: InteractiveElement + Styled + IntoElement + Sized + 'static> HoverFadeExt for E {}

/// A press shade: the hover color moved a little further from the page.
fn pressed(hover: Hsla) -> Hsla {
    let shift = if hover.l > 0.5 { -0.06 } else { 0.06 };
    Hsla {
        l: (hover.l + shift).clamp(0., 1.),
        a: (hover.a + 0.08).min(1.),
        ..hover
    }
}

/// See [`HoverFadeExt::hover_fade`].
pub struct HoverFade<E> {
    id: ElementId,
    element: Option<E>,
    rest: Hsla,
    hover: Hsla,
    press: Hsla,
    disabled: bool,
    /// How much shorter than the element its shape is, above and below: see
    /// [`Self::tap_height`].
    reach: Pixels,
    shape: Option<Shape>,
}

/// The fill and outline of an element that reaches past them.
struct Shape {
    fill: Hsla,
    outline: Option<Hsla>,
    widths: Edges<Pixels>,
    corners: Corners<Pixels>,
}

impl<E> HoverFade<E> {
    /// Fades between these instead, as for a button filled in another color.
    pub fn colors(mut self, rest: Hsla, hover: Hsla) -> Self {
        // Fading from transparent black would pass through gray: fade the
        // hover color's own alpha instead.
        self.rest = if rest.a == 0. {
            Hsla { a: 0., ..hover }
        } else {
            rest
        };
        self.hover = hover;
        self.press = pressed(hover);
        self
    }

    /// Shows this while pressed instead of a shade of the hover color.
    pub fn press(mut self, press: Hsla) -> Self {
        self.press = press;
        self
    }

    /// Changes the element inside, for its own builder methods.
    pub fn map(mut self, f: impl FnOnce(E) -> E) -> Self {
        self.element = self.element.map(f);
        self
    }
}

impl<E: Styled> HoverFade<E> {
    /// Draws the control `visible` high. On touch screens a finger reaches
    /// it from further above and below, over what is around it: it takes no
    /// more room than what shows. Rows of these keep apart by
    /// [`crate::layout::row_gap`].
    pub fn tap_height(mut self, visible: f32) -> Self {
        self.reach = crate::layout::reach(visible);
        let reach = self.reach;
        self.h(crate::layout::target_size(visible)).my(-reach)
    }
}

/// The button's own builder methods, so they reach it (and not the generic
/// ones on its element) whichever order they are called in.
impl HoverFade<gpui_base::Button> {
    /// A disabled button stays at rest under the pointer.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self.map(|b| b.disabled(disabled))
    }

    /// Activation by pointer, Enter and Space, as [`gpui_base::Button::on_click`].
    pub fn on_click(
        self,
        handler: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.map(|b| b.on_click(handler))
    }

    pub fn accessibility_label(self, label: impl Into<gpui::SharedString>) -> Self {
        self.map(|b| b.accessibility_label(label))
    }

    pub fn selected(self, selected: bool) -> Self {
        self.map(|b| gpui_base::Selectable::selected(b, selected))
    }
}

#[derive(Default)]
struct HoverFadeState {
    hovered: Rc<std::cell::Cell<bool>>,
    pressed: Rc<std::cell::Cell<bool>>,
    color: TransitionState<Hsla>,
}

impl<E: InteractiveElement + Styled + IntoElement + 'static> Element for HoverFade<E> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, AnyElement) {
        let (hovered, pressed, color) = window.with_element_state(
            global_id.expect("hover fades have ids"),
            |state: Option<HoverFadeState>, _| {
                let state = state.unwrap_or_default();
                (
                    (
                        state.hovered.clone(),
                        state.pressed.clone(),
                        state.color.clone(),
                    ),
                    state,
                )
            },
        );
        let (target, duration) = if self.disabled {
            (self.rest, HOVER_OUT)
        } else if pressed.get() {
            (self.press, PRESS)
        } else if hovered.get() && !window.last_input_was_touch() {
            // GPUI takes the pointer to stay where a finger last was, over
            // whatever is there by now.
            (self.hover, HOVER_IN)
        } else {
            (self.rest, HOVER_OUT)
        };
        // A color fade moves nothing, so it keeps its timing under reduced
        // motion.
        let policy = Transition::new(duration).reduced_motion(ReducedMotion::Continue);
        let bg = color.sample(target, policy, window, cx).value;

        // A hover only shows here, so only the view this is in draws again. A
        // press is likely to change more than that, and draws the window.
        let view = window.current_view();
        let mut element = self.element.take().expect("laid out once");
        let interactivity: &mut Interactivity = element.interactivity();
        {
            let (hovered, pressed) = (hovered.clone(), pressed.clone());
            interactivity.on_hover(move |&over, _, cx| {
                hovered.set(over);
                if !over {
                    pressed.set(false);
                }
                cx.notify(view);
            });
        }
        {
            let pressed = pressed.clone();
            interactivity.capture_any_mouse_down(move |event, window, _| {
                if event.button == MouseButton::Left {
                    pressed.set(true);
                    window.refresh();
                }
            });
        }
        {
            let pressed = pressed.clone();
            interactivity.capture_any_mouse_up(move |_, window, _| {
                pressed.set(false);
                window.refresh();
            });
        }
        interactivity.on_mouse_up_out(MouseButton::Left, move |_, window, _| {
            if pressed.replace(false) {
                window.refresh();
            }
        });
        let element = if self.reach > px(0.) {
            self.shape = Some(take_shape(&mut element, bg, window));
            element
        } else {
            element.bg(bg)
        };
        let mut element = element.into_any_element();
        (element.request_layout(window, cx), element)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: gpui::Bounds<Pixels>,
        element: &mut AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) {
        element.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: gpui::Bounds<Pixels>,
        element: &mut AnyElement,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(shape) = &self.shape {
            let mut bounds = bounds;
            bounds.origin.y += self.reach;
            bounds.size.height -= self.reach * 2.;
            window.paint_quad(gpui::quad(
                bounds,
                shape.corners.clamp_radii_for_quad_size(bounds.size),
                shape.fill,
                shape.widths,
                shape.outline.unwrap_or_else(gpui::transparent_black),
                gpui::BorderStyle::Solid,
            ));
        }
        element.paint(window, cx);
    }
}

/// Takes the fill and the outline off `element`, to draw them smaller. The
/// outline keeps its place beside the content.
fn take_shape(element: &mut impl Styled, fill: Hsla, window: &Window) -> Shape {
    let rem = window.rem_size();
    let style = element.style();
    let width = |side: Option<gpui::AbsoluteLength>| side.map_or(px(0.), |w| w.to_pixels(rem));
    let widths = &style.border_widths;
    let radius = |corner: Option<gpui::AbsoluteLength>| corner.map_or(px(0.), |r| r.to_pixels(rem));
    let corners = &style.corner_radii;
    let shape = Shape {
        fill,
        outline: style.border_color,
        widths: Edges {
            top: width(widths.top),
            right: width(widths.right),
            bottom: width(widths.bottom),
            left: width(widths.left),
        },
        corners: Corners {
            top_left: radius(corners.top_left),
            top_right: radius(corners.top_right),
            bottom_right: radius(corners.bottom_right),
            bottom_left: radius(corners.bottom_left),
        },
    };
    style.border_color = None;
    style.background = None;
    shape
}

impl<E: Styled> Styled for HoverFade<E> {
    fn style(&mut self) -> &mut StyleRefinement {
        self.element.as_mut().expect("styled before layout").style()
    }
}

impl<E: ParentElement> ParentElement for HoverFade<E> {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        if let Some(element) = &mut self.element {
            element.extend(elements);
        }
    }
}

impl<E: InteractiveElement> InteractiveElement for HoverFade<E> {
    fn interactivity(&mut self) -> &mut Interactivity {
        self.element
            .as_mut()
            .expect("built before layout")
            .interactivity()
    }
}

impl<E: StatefulInteractiveElement> StatefulInteractiveElement for HoverFade<E> {}

// ── overlays ─────────────────────────────────────────────────────────────

/// How visible an overlay keyed `id` is: rising to 1 as it opens, falling
/// to 0 as it closes, and `None` once it is gone. Reduced motion skips
/// straight to the end.
pub fn presence(
    id: &'static str,
    present: bool,
    duration: Duration,
    window: &mut Window,
    cx: &mut App,
) -> Option<f32> {
    let sample = Presence::new(id, present)
        .transition(Transition::new(duration).ease(ease_out))
        .sample(window, cx);
    sample.should_render().then_some(sample.progress)
}

/// Laid over a closing overlay's card, so what is fading away takes no
/// clicks while the rest of the window, no longer covered, does.
pub fn inert(closing: bool) -> Option<gpui::Stateful<gpui::Div>> {
    closing.then(|| {
        gpui::div()
            .id("inert-while-closing")
            .absolute()
            .inset_0()
            .occlude()
    })
}

// ── a list that reorders ─────────────────────────────────────────────────

/// Where a row draws relative to its place in the list while it moves.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowMotion {
    pub offset: Pixels,
    pub opacity: f32,
}

#[derive(Clone, Copy)]
enum Move {
    /// Slides from `from` above (negative) or below its new place.
    Slide(Pixels),
    /// Jumped past other rows, or is new: fades in where it now is.
    Enter,
}

/// Tracks a list's order between frames, so rows that keep their order
/// slide to their new places while a row that jumps, as a conversation
/// does to the top on a new message, fades in where it lands.
pub struct Reorder<K> {
    order: Vec<K>,
    heights: Vec<Pixels>,
    /// What the list shows: a change here, as when filtering, is not a
    /// reorder and moves nothing.
    context: u64,
    moves: HashMap<K, Move>,
    started: Option<Instant>,
}

impl<K> Default for Reorder<K> {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            heights: Vec::new(),
            context: 0,
            moves: HashMap::new(),
            started: None,
        }
    }
}

impl<K: Clone + Eq + Hash> Reorder<K> {
    /// Notes the list's order and row heights now. `context` names what is
    /// listed; when it changes the new order is adopted without motion.
    pub fn update(&mut self, order: &[K], heights: &[Pixels], context: u64, now: Instant) {
        if order == self.order.as_slice() && context == self.context {
            self.heights = heights.to_vec();
            return;
        }
        let animate = context == self.context && !self.order.is_empty();
        if animate {
            self.moves = moves(&self.order, &self.heights, order, heights);
            self.started = (!self.moves.is_empty()).then_some(now);
        } else {
            self.moves.clear();
            self.started = None;
        }
        self.order = order.to_vec();
        self.heights = heights.to_vec();
        self.context = context;
    }

    /// How `key`'s row draws now, if it is still moving.
    pub fn motion(&self, key: &K, now: Instant) -> Option<RowMotion> {
        let t = self.progress(now)?;
        let left = 1. - ease_out(t);
        match self.moves.get(key)? {
            Move::Slide(from) => Some(RowMotion {
                offset: *from * left,
                opacity: 1.,
            }),
            Move::Enter => Some(RowMotion {
                offset: px(0.),
                opacity: 1. - left,
            }),
        }
    }

    /// Whether any row is still moving.
    pub fn running(&self, now: Instant) -> bool {
        self.progress(now).is_some()
    }

    fn progress(&self, now: Instant) -> Option<f32> {
        let started = self.started?;
        let t = now.saturating_duration_since(started).as_secs_f32() / REORDER.as_secs_f32();
        (t < 1.).then_some(t)
    }
}

/// Each moved row's motion from `old` to `new`. The rows that keep their
/// order with each other — the longest run of old positions still
/// increasing — slide; the others jumped, and fade in.
fn moves<K: Clone + Eq + Hash>(
    old: &[K],
    old_heights: &[Pixels],
    new: &[K],
    new_heights: &[Pixels],
) -> HashMap<K, Move> {
    let tops = |heights: &[Pixels], len: usize| {
        let mut y = px(0.);
        (0..len)
            .map(|ix| {
                let top = y;
                y += heights.get(ix).copied().unwrap_or_default();
                top
            })
            .collect::<Vec<_>>()
    };
    let old_tops = tops(old_heights, old.len());
    let new_tops = tops(new_heights, new.len());
    let old_ix: HashMap<&K, usize> = old.iter().enumerate().map(|(ix, k)| (k, ix)).collect();
    let was: Vec<Option<usize>> = new.iter().map(|k| old_ix.get(k).copied()).collect();
    let kept = longest_increasing(&was);

    let mut moves = HashMap::new();
    for (ix, key) in new.iter().enumerate() {
        match was[ix] {
            Some(old) if kept.contains(&ix) => {
                let from = old_tops[old] - new_tops[ix];
                if from != px(0.) {
                    moves.insert(key.clone(), Move::Slide(from));
                }
            }
            _ => {
                moves.insert(key.clone(), Move::Enter);
            }
        }
    }
    moves
}

/// The indices into `seq` of a longest strictly increasing run of its
/// `Some` values.
fn longest_increasing(seq: &[Option<usize>]) -> HashSet<usize> {
    // tails[len] is the index in `seq` ending the best run of length len+1.
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<Option<usize>> = vec![None; seq.len()];
    for (ix, value) in seq.iter().enumerate() {
        let Some(value) = *value else { continue };
        let at = tails.partition_point(|&t| seq[t].is_some_and(|v| v < value));
        prev[ix] = at.checked_sub(1).map(|p| tails[p]);
        if at == tails.len() {
            tails.push(ix);
        } else {
            tails[at] = ix;
        }
    }
    let mut kept = HashSet::new();
    let mut at = tails.last().copied();
    while let Some(ix) = at {
        kept.insert(ix);
        at = prev[ix];
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(n: usize) -> Vec<Pixels> {
        vec![px(10.); n]
    }

    #[test]
    fn a_row_jumping_to_the_top_fades_and_the_rest_slide() {
        let moves = moves(&["a", "b", "c"], &h(3), &["c", "a", "b"], &h(3));
        assert!(matches!(moves["c"], Move::Enter));
        assert!(matches!(moves["a"], Move::Slide(from) if from == px(-10.)));
        assert!(matches!(moves["b"], Move::Slide(from) if from == px(-10.)));
    }

    #[test]
    fn removing_a_row_slides_the_ones_below_up() {
        let moves = moves(&["a", "b", "c"], &h(3), &["a", "c"], &h(2));
        assert!(!moves.contains_key("a"));
        assert!(matches!(moves["c"], Move::Slide(from) if from == px(10.)));
    }

    #[test]
    fn new_rows_fade_in() {
        let moves = moves(&["a"], &h(1), &["n", "a"], &h(2));
        assert!(matches!(moves["n"], Move::Enter));
        assert!(matches!(moves["a"], Move::Slide(from) if from == px(-10.)));
    }

    #[test]
    fn a_changed_context_moves_nothing() {
        let now = Instant::now();
        let mut list = Reorder::default();
        list.update(&["a", "b"], &h(2), 1, now);
        list.update(&["b"], &h(1), 2, now);
        assert!(!list.running(now));
        list.update(&["a", "b"], &h(2), 2, now);
        assert!(list.running(now));
        assert!(!list.running(now + REORDER));
    }

    struct Fading;

    impl gpui::Render for Fading {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            gpui::div()
                .id("button")
                // Clear of the corner, where the pointer starts.
                .m(px(50.))
                .size(px(40.))
                .hover_fade(gpui::black(), gpui::white())
        }
    }

    #[gpui::test]
    fn only_a_pointer_leaves_a_control_hovered(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_base::init);
        let window = cx.add_window(|_, _| Fading);
        let mut cx = gpui::VisualTestContext::from_window(window.into(), cx);
        let shown = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..3 {
                cx.executor().advance_clock(Duration::from_secs(1));
                cx.run_until_parked();
                cx.update(|window, cx| {
                    window.refresh();
                    let _ = window.draw(cx);
                });
            }
            cx.update(|window, _| window.painted_quads()[0].background)
        };
        let at = gpui::point(px(70.), px(70.));
        let rest = shown(&mut cx);
        cx.simulate_mouse_move(at, None, gpui::Modifiers::default());
        assert_ne!(shown(&mut cx), rest);
        for phase in [gpui::TouchPhase::Started, gpui::TouchPhase::Ended] {
            cx.simulate_event(gpui::TouchEvent {
                id: gpui::TouchId(1),
                phase,
                position: at,
                predicted_position: None,
                force: None,
            });
        }
        assert_eq!(shown(&mut cx), rest);
    }
}
