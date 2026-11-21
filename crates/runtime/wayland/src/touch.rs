//! Touch points: which window each finger of the seat's `wl_touch` is down in, and the finger id
//! Slint knows it by. The Wayland objects and the dispatch are `crate::state`'s.

use i_slint_core::{
    input::{TouchHistory, TouchPhase},
    lengths::LogicalPoint,
    platform::InternalEvent,
};
use slint::platform::WindowEvent;

use crate::{layer::KeyboardInteractivity, scale::narrow};

/// A finger that is down.
#[derive(Debug, PartialEq)]
pub(crate) struct Finger<W> {
    /// The id Slint tracks it by: the lowest one no other finger down uses.
    pub(crate) id: i32,
    pub(crate) window: W,
    /// Where it was last, in the window's logical pixels; `up` carries no position.
    pub(crate) position: (f64, f64),
}

struct Point<W> {
    /// The id the compositor gave the touch point, unique among the points of the seat.
    wl_id: i32,
    finger: Finger<W>,
}

/// The fingers down. A finger stays with the window its `down` landed in until it lifts, whatever
/// the motion events say about where it is.
pub(crate) struct Touches<W> {
    points: Vec<Point<W>>,
}

impl<W> Default for Touches<W> {
    fn default() -> Self {
        Self { points: Vec::new() }
    }
}

impl<W: Clone> Touches<W> {
    /// A finger went down in `window`; its id for Slint. A touch point the compositor puts down
    /// twice without lifting is the same finger.
    pub(crate) fn down(&mut self, wl_id: i32, window: W, position: (f64, f64)) -> i32 {
        if let Some(point) = self.points.iter_mut().find(|point| point.wl_id == wl_id) {
            point.finger.window = window;
            point.finger.position = position;
            return point.finger.id;
        }
        let id = (0..i32::MAX)
            .find(|id| self.points.iter().all(|point| point.finger.id != *id))
            .unwrap_or(0);
        self.points.push(Point {
            wl_id,
            finger: Finger {
                id,
                window,
                position,
            },
        });
        id
    }

    /// A touch point that is down moved; the finger, or `None` for one that isn't down.
    pub(crate) fn moved(&mut self, wl_id: i32, position: (f64, f64)) -> Option<&Finger<W>> {
        let point = self.points.iter_mut().find(|point| point.wl_id == wl_id)?;
        point.finger.position = position;
        Some(&point.finger)
    }

    /// A finger lifted; its id is free again.
    pub(crate) fn up(&mut self, wl_id: i32) -> Option<Finger<W>> {
        let index = self.points.iter().position(|point| point.wl_id == wl_id)?;
        Some(self.points.remove(index).finger)
    }

    /// Every finger ended: the compositor cancelled the touch sequence, or the touch device went.
    pub(crate) fn end_all(&mut self) -> Vec<Finger<W>> {
        self.points.drain(..).map(|point| point.finger).collect()
    }

    /// The fingers down in the windows `same` picks end: their window is gone.
    pub(crate) fn end_in(&mut self, same: impl Fn(&W) -> bool) -> Vec<Finger<W>> {
        let (ended, kept) = std::mem::take(&mut self.points)
            .into_iter()
            .partition(|point| same(&point.finger.window));
        self.points = kept;
        ended
            .into_iter()
            .map(|point: Point<W>| point.finger)
            .collect()
    }
}

/// What a finger does to Slint's window: its touch path turns the first finger into a pointer,
/// two fingers into a pinch, and ends the hover when the finger lifts.
pub(crate) fn slint_touch(finger: i32, position: (f64, f64), phase: TouchPhase) -> WindowEvent {
    WindowEvent::internal(InternalEvent::Touch {
        id: finger,
        position: LogicalPoint::new(narrow(position.0), narrow(position.1)),
        phase,
        event_time: None,
        history: TouchHistory::default(),
    })
}

/// Whether a window that a finger touched needs the keyboard placed exclusive. sway focuses a
/// layer surface on a click but not on a touch, so a text field tapped in a window that takes the
/// keyboard `OnDemand` would never get keys. The exclusive placement has to last as long as the
/// field is focused: back to on-demand, sway takes the keyboard away again at the same commit
/// (`arrange_layers` unfocuses a focused layer that isn't exclusive any more). While the session
/// is locked, layer surfaces take no keyboard at all.
pub(crate) fn touch_keyboard_wanted(
    locking: bool,
    configured: KeyboardInteractivity,
    touched: bool,
    text_input_focused: bool,
) -> bool {
    !locking && configured == KeyboardInteractivity::OnDemand && touched && text_input_focused
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(fingers: &[Finger<&str>]) -> Vec<i32> {
        fingers.iter().map(|finger| finger.id).collect()
    }

    #[test]
    fn two_fingers_have_their_own_ids_and_a_lifted_one_is_reused() {
        let mut touches = Touches::default();
        assert_eq!(touches.down(7, "bar", (1.0, 2.0)), 0);
        assert_eq!(touches.down(3, "panel", (3.0, 4.0)), 1);

        let lifted = touches.up(7).expect("down");
        assert_eq!((lifted.id, lifted.window), (0, "bar"));
        assert!(touches.up(7).is_none());
        assert_eq!(
            touches.down(9, "panel", (0.0, 0.0)),
            0,
            "the lowest free id"
        );
        assert_eq!(
            touches.moved(3, (5.0, 6.0)).map(|finger| finger.id),
            Some(1)
        );
    }

    #[test]
    fn a_finger_stays_with_its_window_and_remembers_where_it_was() {
        let mut touches = Touches::default();
        touches.down(1, "bar", (1.0, 1.0));
        touches.down(2, "panel", (2.0, 2.0));

        let moved = touches.moved(2, (9.0, 8.0)).expect("down");
        assert_eq!((moved.window, moved.position), ("panel", (9.0, 8.0)));
        let lifted = touches.up(2).expect("down");
        assert_eq!((lifted.window, lifted.position), ("panel", (9.0, 8.0)));
        assert_eq!(touches.up(1).map(|finger| finger.window), Some("bar"));
    }

    #[test]
    fn a_touch_point_put_down_twice_is_one_finger() {
        let mut touches = Touches::default();
        assert_eq!(touches.down(5, "bar", (0.0, 0.0)), 0);
        assert_eq!(touches.down(5, "bar", (0.0, 0.0)), 0);
        assert_eq!(touches.down(6, "bar", (0.0, 0.0)), 1);
    }

    #[test]
    fn ending_all_returns_every_finger_and_frees_the_ids() {
        let mut touches = Touches::default();
        touches.down(1, "bar", (0.0, 0.0));
        touches.down(2, "panel", (0.0, 0.0));

        assert_eq!(ids(&touches.end_all()), vec![0, 1]);
        assert!(touches.moved(1, (0.0, 0.0)).is_none());
        assert!(touches.up(2).is_none());
        assert_eq!(touches.down(8, "bar", (0.0, 0.0)), 0);
    }

    #[test]
    fn the_fingers_of_a_gone_window_end_and_the_others_stay() {
        let mut touches = Touches::default();
        touches.down(1, "bar", (0.0, 0.0));
        touches.down(2, "panel", (0.0, 0.0));
        touches.down(3, "bar", (0.0, 0.0));

        assert_eq!(ids(&touches.end_in(|window| *window == "bar")), vec![0, 2]);
        assert_eq!(touches.up(2).map(|finger| finger.id), Some(1));
    }

    #[test]
    fn an_unknown_touch_point_does_nothing() {
        let mut touches: Touches<&str> = Touches::default();
        assert!(touches.moved(4, (0.0, 0.0)).is_none());
        assert!(touches.up(4).is_none());
        assert_eq!(ids(&touches.end_all()), Vec::<i32>::new());
    }

    #[test]
    fn a_touch_reaches_slint_at_its_logical_position() {
        let event = slint_touch(1, (12.5, 30.0), TouchPhase::Started);
        let internal = match &event {
            WindowEvent::Internal(internal) => Some(&**internal),
            _ => None,
        };
        assert_eq!(
            internal,
            Some(&InternalEvent::Touch {
                id: 1,
                position: LogicalPoint::new(12.5, 30.0),
                phase: TouchPhase::Started,
                event_time: None,
                history: TouchHistory::default(),
            })
        );
    }

    #[test]
    fn a_tapped_text_field_in_an_on_demand_window_takes_the_keyboard_exclusively() {
        use KeyboardInteractivity::{Exclusive, None, OnDemand};
        assert!(touch_keyboard_wanted(false, OnDemand, true, true));
        assert!(
            !touch_keyboard_wanted(false, OnDemand, true, false),
            "no field"
        );
        assert!(
            !touch_keyboard_wanted(false, OnDemand, false, true),
            "not touched"
        );
        assert!(!touch_keyboard_wanted(false, None, true, true));
        assert!(
            !touch_keyboard_wanted(false, Exclusive, true, true),
            "already exclusive"
        );
        assert!(!touch_keyboard_wanted(true, OnDemand, true, true), "locked");
    }
}
