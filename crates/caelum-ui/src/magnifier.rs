// SPDX-License-Identifier: AGPL-3.0-or-later
// Additional permission under AGPLv3 section 7: see LICENSE-EXCEPTION.md.

//! The system's magnifier, which shows the text under a finger that selects:
//! one that drags a handle, or that moves on after a long press.

use std::rc::Rc;

use gpui::{App, Entity, Global, Pixels, Point, Window, point, px};
use gpui_base::input::{InputBaseState, InputModeKind};
use gpui_base::{SelectionEdge, TouchSelectionSnapshot};

/// What to magnify, in the window's physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Magnified {
    /// The middle of the line, at the finger.
    pub center: Point<f32>,
    pub line_height: f32,
}

/// Shows the system's magnifier, moves it, or closes it.
pub type Magnify = Rc<dyn Fn(Option<Magnified>)>;

struct System(Magnify);

impl Global for System {}

/// How far past the selected text the magnifier follows the finger.
const REACH: Pixels = px(16.);
/// How far a finger that holds the text moves before it selects more.
const SLOP: f64 = 8.;

/// Has every field use the system's magnifier.
pub(crate) fn use_system(magnify: &Magnify, cx: &mut App) {
    if !cx.has_global::<System>() {
        cx.set_global(System(magnify.clone()));
    }
}

/// One field's use of the magnifier. It closes with the field.
pub(crate) struct Loupe {
    magnify: Magnify,
    finger: Option<Point<Pixels>>,
    /// From the finger to the end it drags, which it holds from beside.
    grab: Pixels,
    shown: Option<Magnified>,
}

impl Drop for Loupe {
    fn drop(&mut self) {
        self.release();
    }
}

impl Loupe {
    /// The one of the field being painted, where the system has a magnifier.
    pub(crate) fn of<M: InputModeKind>(
        field: &Entity<InputBaseState<M>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        let magnify = cx.try_global::<System>()?.0.clone();
        let key = ("magnifier", field.entity_id());
        Some(window.use_keyed_state(key, cx, |_, _| Self {
            magnify,
            finger: None,
            grab: px(0.),
            shown: None,
        }))
    }

    /// The finger took hold of the end at `caret`.
    pub(crate) fn grab(&mut self, finger: Point<Pixels>, caret: Pixels) {
        self.grab = caret - finger.x;
        self.finger = Some(finger);
    }

    /// The finger that drags an end moved.
    pub(crate) fn drag(&mut self, finger: Point<Pixels>) {
        self.finger = Some(finger);
    }

    /// The finger that held the text at `from` moved.
    pub(crate) fn sweep(&mut self, from: Point<Pixels>, finger: Point<Pixels>) {
        if self.finger.is_some() || (finger - from).magnitude() > SLOP {
            self.grab = px(0.);
            self.finger = Some(finger);
        }
    }

    /// The finger lifted.
    pub(crate) fn release(&mut self) {
        self.finger = None;
        if self.shown.take().is_some() {
            (self.magnify)(None);
        }
    }

    /// Has the magnifier match the selection as it is laid out now.
    pub(crate) fn follow(&mut self, selection: Option<TouchSelectionSnapshot>, scale: f32) {
        let Some(finger) = self.finger else {
            return;
        };
        let now = selection
            .and_then(|s| magnified(&s, point(finger.x + self.grab, finger.y)))
            .map(|(center, line_height)| Magnified {
                center: center.map(|p| f32::from(p) * scale),
                line_height: f32::from(line_height) * scale,
            });
        if self.shown != now {
            self.shown = now;
            (self.magnify)(now);
        }
    }
}

/// Whether the handle at `edge` hangs over the line that is magnified for the
/// other one, and would hide its text.
pub(crate) fn covered(
    selection: &TouchSelectionSnapshot,
    edge: SelectionEdge,
    window: &Window,
    cx: &App,
) -> bool {
    let Some(dragged) = selection.dragging().filter(|d| *d != edge) else {
        return false;
    };
    let line = selection.edge(dragged);
    let top = selection.edge(edge).bottom();
    let (_, below) = crate::select_handles::extent(window, cx);
    cx.has_global::<System>() && top < line.bottom() && top + below > line.top()
}

/// The place to magnify for a finger at `finger`, and the line's height.
fn magnified(
    selection: &TouchSelectionSnapshot,
    finger: Point<Pixels>,
) -> Option<(Point<Pixels>, Pixels)> {
    let (start, end) = (selection.start(), selection.end());
    let edge = selection.dragging().unwrap_or_else(|| {
        let away = |line: Pixels| (line - finger.y).abs();
        if away(start.center().y) < away(end.center().y) {
            SelectionEdge::Start
        } else {
            SelectionEdge::End
        }
    });
    if !selection.is_edge_visible(edge) {
        return None;
    }
    let caret = selection.edge(edge);
    // A dragged end is where the finger is. One that sweeps is somewhere in
    // the selected part of the line.
    let other = if selection.dragging().is_some() {
        caret.left()
    } else if start.top() == end.top() {
        selection.edge(edge.opposite()).left()
    } else {
        finger.x
    };
    let left = caret.left().min(other) - REACH;
    let right = caret.left().max(other) + REACH;
    Some((
        point(finger.x.max(left).min(right), caret.center().y),
        caret.size.height,
    ))
}
