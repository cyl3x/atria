//! What a drag out of a window needs from the input before it: the press or touch it starts from.
//! The compositor takes a drag only for the serial of the press that began the grab, while that
//! press is the only button down and the surface is the one the pointer is in, so this notes
//! each of those as they come, and a window's `start_drag` reads it. Everything here is pure.

use std::rc::Weak;

use wayland_client::protocol::wl_surface::WlSurface;

use crate::window::LayerWindow;

/// What the drag started from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Via {
    Pointer,
    /// The finger with this id.
    Touch(i32),
}

/// The press or touch down a drag starts from.
#[derive(Debug, Clone)]
pub(crate) struct Origin<S = WlSurface, W = Weak<LayerWindow>> {
    pub(crate) serial: u32,
    /// The surface that had the pointer or the finger.
    pub(crate) surface: S,
    /// The window of that surface.
    pub(crate) window: W,
    pub(crate) via: Via,
}

/// The origin a drag would start from, and how many buttons are down.
#[derive(Debug, Clone)]
pub(crate) struct Origins<S = WlSurface, W = Weak<LayerWindow>> {
    origin: Option<Origin<S, W>>,
    buttons: u32,
}

impl<S, W> Default for Origins<S, W> {
    fn default() -> Self {
        Self {
            origin: None,
            buttons: 0,
        }
    }
}

impl<S, W> Origins<S, W> {
    /// A button went down on `surface`. The first one is the origin: the compositor's grab is
    /// the serial of the press that began it, whichever button is left when a drag starts.
    pub(crate) fn pressed(&mut self, serial: u32, surface: S, window: W) {
        if self.buttons == 0 {
            self.origin = Some(Origin {
                serial,
                surface,
                window,
                via: Via::Pointer,
            });
        }
        self.buttons = self.buttons.saturating_add(1);
    }

    /// A button went up.
    pub(crate) fn released(&mut self) {
        self.buttons = self.buttons.saturating_sub(1);
        if self.buttons == 0 && self.is_pointer() {
            self.origin = None;
        }
    }

    /// The pointer entered or left a surface: no button of it is held on, since the compositor
    /// keeps the pointer in a surface while one is.
    pub(crate) fn pointer_moved_surface(&mut self) {
        self.buttons = 0;
        if self.is_pointer() {
            self.origin = None;
        }
    }

    /// A finger went down on `surface`.
    pub(crate) fn touched(&mut self, serial: u32, surface: S, window: W, id: i32) {
        self.origin = Some(Origin {
            serial,
            surface,
            window,
            via: Via::Touch(id),
        });
    }

    /// The finger `id` went up.
    pub(crate) fn lifted(&mut self, id: i32) {
        if self
            .origin
            .as_ref()
            .is_some_and(|origin| origin.via == Via::Touch(id))
        {
            self.origin = None;
        }
    }

    /// The seat cancelled its touches.
    pub(crate) fn lifted_all(&mut self) {
        if !self.is_pointer() {
            self.origin = None;
        }
    }

    /// The pointer's button that started a drag is down still.
    pub(crate) fn pointer_down(&self) -> bool {
        self.buttons > 0 && self.is_pointer()
    }

    fn is_pointer(&self) -> bool {
        self.origin
            .as_ref()
            .is_some_and(|origin| origin.via == Via::Pointer)
    }

    /// The origin of a drag started in the window `is` picks, if the compositor would take one:
    /// a pointer press with no other button down, or a finger.
    pub(crate) fn for_window(&self, is: impl Fn(&W) -> bool) -> Option<&Origin<S, W>> {
        self.origin
            .as_ref()
            .filter(|origin| is(&origin.window))
            .filter(|origin| origin.via != Via::Pointer || self.buttons == 1)
    }
}

/// Why a drag out of a window stays in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The session is locked, or locking.
    Locked,
    /// A drag is under way or waits to be finished.
    Busy,
    /// The seat has no data device, or the manager lacks the version that drags need.
    NoDevice,
    /// The data has no text and no absolute path to give.
    NoOffer,
    /// The `DragArea` allows neither copy nor move.
    NoActions,
    /// No press or touch of this window would be taken.
    NoOrigin,
}

impl Refusal {
    /// The first of `checks` whose condition holds.
    pub(crate) fn first(checks: [(bool, Self); 6]) -> Option<Self> {
        checks
            .into_iter()
            .find_map(|(holds, refusal)| holds.then_some(refusal))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Test = Origins<&'static str, u8>;

    fn is(window: u8) -> impl Fn(&u8) -> bool {
        move |other| *other == window
    }

    #[test]
    fn a_lone_press_is_an_origin_for_its_window_only() {
        let mut origins = Test::default();
        assert!(origins.for_window(is(1)).is_none());
        origins.pressed(7, "a", 1);
        let origin = origins.for_window(is(1)).unwrap();
        assert_eq!(
            (origin.serial, origin.surface, origin.via),
            (7, "a", Via::Pointer)
        );
        assert!(origins.for_window(is(2)).is_none());
        assert!(origins.pointer_down());
    }

    #[test]
    fn a_second_button_takes_the_origin_away_until_it_is_up_and_the_first_press_stays_the_origin() {
        let mut origins = Test::default();
        origins.pressed(7, "a", 1);
        origins.pressed(8, "a", 1);
        assert!(origins.for_window(is(1)).is_none());
        origins.released();
        assert_eq!(
            origins.for_window(is(1)).map(|origin| origin.serial),
            Some(7)
        );
        origins.released();
        assert!(origins.for_window(is(1)).is_none());
        assert!(!origins.pointer_down());
    }

    #[test]
    fn a_button_released_too_often_is_not_below_none() {
        let mut origins = Test::default();
        origins.released();
        origins.released();
        origins.pressed(1, "a", 1);
        assert!(origins.for_window(is(1)).is_some());
    }

    #[test]
    fn the_pointer_changing_surface_forgets_the_buttons() {
        let mut origins = Test::default();
        origins.pressed(7, "a", 1);
        origins.pointer_moved_surface();
        assert!(origins.for_window(is(1)).is_none());
        assert!(!origins.pointer_down());
        // the press after counts from none
        origins.pressed(9, "b", 2);
        assert_eq!(
            origins.for_window(is(2)).map(|origin| origin.serial),
            Some(9)
        );
    }

    #[test]
    fn a_finger_is_an_origin_until_it_lifts_and_needs_no_button_count() {
        let mut origins = Test::default();
        origins.touched(3, "t", 1, 5);
        assert_eq!(
            origins.for_window(is(1)).map(|origin| origin.via),
            Some(Via::Touch(5))
        );
        assert!(!origins.pointer_down());
        origins.lifted(6);
        assert!(origins.for_window(is(1)).is_some());
        origins.lifted(5);
        assert!(origins.for_window(is(1)).is_none());
        origins.touched(4, "t", 1, 6);
        origins.lifted_all();
        assert!(origins.for_window(is(1)).is_none());
    }

    #[test]
    fn touch_events_leave_a_pointer_origin_alone_and_the_pointer_leaves_a_finger() {
        let mut origins = Test::default();
        origins.pressed(7, "a", 1);
        origins.lifted(0);
        origins.lifted_all();
        assert!(origins.for_window(is(1)).is_some());
        let mut origins = Test::default();
        origins.touched(3, "t", 1, 5);
        origins.pointer_moved_surface();
        origins.released();
        assert!(origins.for_window(is(1)).is_some());
    }

    #[test]
    fn a_drag_stays_in_the_window_for_the_first_reason_that_holds() {
        let none = [false; 6];
        let reasons = [
            Refusal::Locked,
            Refusal::Busy,
            Refusal::NoDevice,
            Refusal::NoOffer,
            Refusal::NoActions,
            Refusal::NoOrigin,
        ];
        let checks = |holding: [bool; 6]| {
            let mut checks = [(false, Refusal::Locked); 6];
            for (slot, (holds, reason)) in checks.iter_mut().zip(holding.into_iter().zip(reasons)) {
                *slot = (holds, reason);
            }
            checks
        };
        assert_eq!(Refusal::first(checks(none)), None);
        for (index, reason) in reasons.into_iter().enumerate() {
            let mut one = none;
            if let Some(slot) = one.get_mut(index) {
                *slot = true;
            }
            assert_eq!(Refusal::first(checks(one)), Some(reason));
        }
        assert_eq!(Refusal::first(checks([true; 6])), Some(Refusal::Locked));
    }

    /// Random presses and touches against the origins, checked against the buttons counted from
    /// the events alone.
    mod fuzz {
        use proptest::{prelude::*, sample::select};

        use super::*;

        #[derive(Debug, Clone)]
        enum Op {
            Press(u32, u8),
            Release,
            MovedSurface,
            Touch(u32, u8, i32),
            Lift(i32),
            LiftAll,
        }

        fn op() -> impl Strategy<Value = Op> {
            let id = select(vec![0, 1, 2, -1]);
            prop_oneof![
                4 => (any::<u32>(), 0u8..3).prop_map(|(serial, window)| Op::Press(serial, window)),
                4 => Just(Op::Release),
                1 => Just(Op::MovedSurface),
                2 => (any::<u32>(), 0u8..3, id.clone()).prop_map(|(serial, window, id)| Op::Touch(serial, window, id)),
                2 => id.prop_map(Op::Lift),
                1 => Just(Op::LiftAll),
            ]
        }

        proptest! {
            #[test]
            fn presses_and_touches_keep_one_origin_and_the_count_of_buttons(ops in proptest::collection::vec(op(), 0..80)) {
                let mut origins = Test::default();
                // the buttons down as the events say, never below none
                let mut buttons = 0u32;
                for op in ops {
                    match op {
                        Op::Press(serial, window) => {
                            origins.pressed(serial, "s", window);
                            buttons += 1;
                        }
                        Op::Release => {
                            origins.released();
                            buttons = buttons.saturating_sub(1);
                        }
                        Op::MovedSurface => {
                            origins.pointer_moved_surface();
                            buttons = 0;
                        }
                        Op::Touch(serial, window, id) => origins.touched(serial, "t", window, id),
                        Op::Lift(id) => origins.lifted(id),
                        Op::LiftAll => origins.lifted_all(),
                    }
                    assert_eq!(origins.buttons, buttons);
                    let via = origins.origin.as_ref().map(|origin| origin.via);
                    // a pointer origin is a press that is still down
                    if via == Some(Via::Pointer) {
                        assert!(buttons >= 1);
                    }
                    assert_eq!(origins.pointer_down(), buttons > 0 && via == Some(Via::Pointer));
                    // the compositor takes one button or one finger, never two buttons
                    for window in 0..3 {
                        if let Some(origin) = origins.for_window(is(window)) {
                            assert_eq!(origin.window, window);
                            assert!(origin.via != Via::Pointer || buttons == 1);
                        }
                    }
                    let any_window = (0..3).filter_map(|window| origins.for_window(is(window))).count();
                    assert!(any_window <= 1);
                }
            }
        }
    }
}
