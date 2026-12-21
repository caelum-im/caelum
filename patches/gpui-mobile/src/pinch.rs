//! Two fingers on the screen pinch.
//!
//! GPUI's touch recognizer follows one contact at a time, ignores the others
//! and recognizes no pinch, so on Android two fingers only ever scrolled.
//! This tracker watches the raw contacts before they reach the recognizer.
//! When a second finger comes down, the first one's gesture is cancelled
//! (whatever it was becoming: a tap, a long press, a pan or a claimed drag)
//! and both fingers are kept from GPUI: their movement becomes
//! [`PinchEvent`]s at the point between them, whose `delta` is how much the
//! distance between them grew since the last event. When either lifts, the
//! pinch ends, and the other finger stays kept from GPUI until it lifts too,
//! so the content does not jump into a pan. A finger coming down again while
//! one is still held starts a new pinch.
//!
//! Main thread only, like everything in GPUI.

use gpui::{Modifiers, PinchEvent, Pixels, Point, TouchPhase};

/// What to do with a raw contact event.
#[derive(Debug)]
pub(crate) enum Step {
    /// Relay it to GPUI as usual.
    Pass,
    /// Keep it from GPUI.
    Swallow,
    /// A pinch begins: cancel the GPUI contact of the Android pointer
    /// `cancel` (at its last position), if it reached GPUI, then send
    /// `event`.
    Start {
        cancel: Option<(i32, Point<Pixels>)>,
        event: PinchEvent,
    },
    /// Send `event` instead of the contact's.
    Pinch(PinchEvent),
}

struct Pinching {
    /// The Android pointer IDs of the two fingers.
    fingers: (i32, i32),
    /// How far apart they last were.
    distance: f32,
}

pub(crate) struct PinchTracker {
    /// The contacts down, by Android pointer ID, with where they last were,
    /// in the order they came down.
    down: Vec<(i32, Point<Pixels>)>,
    pinching: Option<Pinching>,
    /// Contacts kept from GPUI until they lift.
    held: Vec<i32>,
}

impl PinchTracker {
    pub(crate) fn new() -> Self {
        Self {
            down: Vec::new(),
            pinching: None,
            held: Vec::new(),
        }
    }

    /// Takes in a raw contact event of the Android pointer `id`.
    pub(crate) fn touch(&mut self, id: i32, phase: TouchPhase, position: Point<Pixels>) -> Step {
        match phase {
            TouchPhase::Started => {
                self.down.retain(|(other, _)| *other != id);
                self.down.push((id, position));
                if self.pinching.is_some() {
                    self.held.push(id);
                    return Step::Swallow;
                }
                let Some(&(first, at)) = self.down.iter().find(|(other, _)| *other != id) else {
                    return Step::Pass;
                };
                let cancel = (!self.held.contains(&first)).then_some((first, at));
                self.held.retain(|held| *held != first);
                self.held.extend([first, id]);
                self.pinching = Some(Pinching {
                    fingers: (first, id),
                    distance: distance(at, position),
                });
                Step::Start {
                    cancel,
                    event: pinch(middle(at, position), 0., TouchPhase::Started),
                }
            }
            TouchPhase::Moved => {
                if let Some((_, at)) = self.down.iter_mut().find(|(other, _)| *other == id) {
                    *at = position;
                }
                match self.pinch_points(id) {
                    Some((a, b)) => {
                        let pinching = self.pinching.as_mut().expect("pinching");
                        let now = distance(a, b);
                        let delta = if pinching.distance > 0. {
                            now / pinching.distance - 1.
                        } else {
                            0.
                        };
                        pinching.distance = now;
                        Step::Pinch(pinch(middle(a, b), delta, TouchPhase::Moved))
                    }
                    None if self.held.contains(&id) => Step::Swallow,
                    None => Step::Pass,
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                let ended = self.pinch_points(id).map(|(a, b)| middle(a, b));
                self.down.retain(|(other, _)| *other != id);
                let held = self.held.contains(&id);
                self.held.retain(|other| *other != id);
                match ended {
                    Some(at) => {
                        self.pinching = None;
                        Step::Pinch(pinch(at, 0., TouchPhase::Ended))
                    }
                    None if held => Step::Swallow,
                    None => Step::Pass,
                }
            }
        }
    }

    /// Where the pinch's two fingers are, if `id` is one of them.
    fn pinch_points(&self, id: i32) -> Option<(Point<Pixels>, Point<Pixels>)> {
        let (a, b) = self.pinching.as_ref()?.fingers;
        if id != a && id != b {
            return None;
        }
        let at = |finger: i32| {
            self.down
                .iter()
                .find(|(other, _)| *other == finger)
                .map(|(_, at)| *at)
        };
        Some((at(a)?, at(b)?))
    }
}

fn distance(a: Point<Pixels>, b: Point<Pixels>) -> f32 {
    (a - b).magnitude() as f32
}

fn middle(a: Point<Pixels>, b: Point<Pixels>) -> Point<Pixels> {
    gpui::point((a.x + b.x) / 2., (a.y + b.y) / 2.)
}

fn pinch(position: Point<Pixels>, delta: f32, phase: TouchPhase) -> PinchEvent {
    PinchEvent {
        position,
        delta,
        modifiers: Modifiers::default(),
        phase,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px};

    // `PinchEvent` itself cannot be compared.
    impl PartialEq for Step {
        fn eq(&self, other: &Self) -> bool {
            let event = |event: &PinchEvent| (event.position, event.delta, event.phase);
            match (self, other) {
                (Step::Pass, Step::Pass) | (Step::Swallow, Step::Swallow) => true,
                (
                    Step::Start { cancel, event: a },
                    Step::Start {
                        cancel: other,
                        event: b,
                    },
                ) => cancel == other && event(a) == event(b),
                (Step::Pinch(a), Step::Pinch(b)) => event(a) == event(b),
                _ => false,
            }
        }
    }

    fn at(x: f32, y: f32) -> Point<Pixels> {
        point(px(x), px(y))
    }

    fn pinched(step: Step) -> (Point<Pixels>, f32, TouchPhase) {
        match step {
            Step::Pinch(event) | Step::Start { event, .. } => {
                (event.position, event.delta, event.phase)
            }
            other => panic!("not a pinch: {other:?}"),
        }
    }

    #[test]
    fn one_finger_passes_through() {
        let mut tracker = PinchTracker::new();
        assert_eq!(
            tracker.touch(7, TouchPhase::Started, at(10., 10.)),
            Step::Pass
        );
        assert_eq!(
            tracker.touch(7, TouchPhase::Moved, at(30., 10.)),
            Step::Pass
        );
        assert_eq!(
            tracker.touch(7, TouchPhase::Ended, at(30., 10.)),
            Step::Pass
        );
    }

    #[test]
    fn a_second_finger_cancels_the_first_and_pinches() {
        let mut tracker = PinchTracker::new();
        assert_eq!(
            tracker.touch(0, TouchPhase::Started, at(100., 100.)),
            Step::Pass
        );
        assert_eq!(
            tracker.touch(0, TouchPhase::Moved, at(100., 110.)),
            Step::Pass
        );
        let start = tracker.touch(1, TouchPhase::Started, at(100., 210.));
        let Step::Start { cancel, event } = start else {
            panic!("no pinch: {start:?}");
        };
        assert_eq!(cancel, Some((0, at(100., 110.))));
        assert_eq!(
            (event.position, event.delta, event.phase),
            (at(100., 160.), 0., TouchPhase::Started)
        );
        // 100 apart, then 150: half again as far.
        assert_eq!(
            pinched(tracker.touch(1, TouchPhase::Moved, at(100., 260.))),
            (at(100., 185.), 0.5, TouchPhase::Moved)
        );
        // Then back to 100: a third less.
        let (_, delta, _) = pinched(tracker.touch(0, TouchPhase::Moved, at(100., 160.)));
        assert!((delta + 1. / 3.).abs() < 1e-6, "{delta}");
        assert_eq!(
            pinched(tracker.touch(0, TouchPhase::Ended, at(100., 160.))),
            (at(100., 210.), 0., TouchPhase::Ended)
        );
        // The finger left down stays away from GPUI.
        assert_eq!(
            tracker.touch(1, TouchPhase::Moved, at(90., 250.)),
            Step::Swallow
        );
        assert_eq!(
            tracker.touch(1, TouchPhase::Ended, at(90., 250.)),
            Step::Swallow
        );
        // Then all is as before.
        assert_eq!(
            tracker.touch(2, TouchPhase::Started, at(10., 10.)),
            Step::Pass
        );
    }

    #[test]
    fn a_finger_put_down_again_pinches_again_without_cancelling() {
        let mut tracker = PinchTracker::new();
        tracker.touch(0, TouchPhase::Started, at(0., 0.));
        tracker.touch(1, TouchPhase::Started, at(0., 100.));
        tracker.touch(1, TouchPhase::Ended, at(0., 100.));
        // Finger 0, still down, never went back to GPUI: nothing to cancel.
        let start = tracker.touch(1, TouchPhase::Started, at(0., 50.));
        assert!(
            matches!(start, Step::Start { cancel: None, .. }),
            "{start:?}"
        );
        assert_eq!(
            pinched(tracker.touch(1, TouchPhase::Moved, at(0., 100.))).1,
            1.
        );
    }

    #[test]
    fn a_third_finger_is_kept_away_and_ignored() {
        let mut tracker = PinchTracker::new();
        tracker.touch(0, TouchPhase::Started, at(0., 0.));
        tracker.touch(1, TouchPhase::Started, at(0., 100.));
        assert_eq!(
            tracker.touch(2, TouchPhase::Started, at(50., 50.)),
            Step::Swallow
        );
        assert_eq!(
            tracker.touch(2, TouchPhase::Moved, at(60., 50.)),
            Step::Swallow
        );
        assert_eq!(
            tracker.touch(2, TouchPhase::Ended, at(60., 50.)),
            Step::Swallow
        );
        assert_eq!(
            pinched(tracker.touch(1, TouchPhase::Moved, at(0., 200.))).1,
            1.
        );
    }
}
