//! Desktop mode's virtual pointer and keyboard as events: which keys are down, and the fractions
//! of a pixel or wheel notch carried to the next motion. Sending them to the compositor is the
//! virtual devices' (`wayland.rs`).
//!
//! # Notes
//!
//! - **Desktop mode:** a Wayland virtual pointer and virtual keyboard, made when it turns on and
//!   destroyed when it turns off, after the buttons and keys held are released. The left stick
//!   points (1400 px/s at full deflection before `acceleration`, squared past a dead zone of
//!   15 %), the right one scrolls (14 notches/s, high-resolution wheel events with a legacy notch
//!   per 120), R2 and L2 click; with `KeysTo::Apps` the D-pad, cross, and circle are arrow keys,
//!   Enter, and Escape, which the compositor repeats, and L1 and R1 are left to the shell's
//!   desktop actions. Handing keys between shell and applications lets go of what was held.
//!   Devices that can't be made or written are `Desktop::Failed` with the reason.

use crate::codes::{
    EV_KEY, EV_REL, REL_HWHEEL, REL_HWHEEL_HI_RES, REL_WHEEL, REL_WHEEL_HI_RES, REL_X, REL_Y,
};
use crate::event::RawEvent;

/// A wheel notch in high-resolution units, as the kernel defines them.
const NOTCH: i32 = 120;

#[derive(Debug, Default)]
pub(crate) struct Pointer {
    down: Vec<u16>,
    /// Fractions of a pixel, carried to the next motion.
    rest_x: f64,
    rest_y: f64,
    /// Fractions of a high-resolution unit, vertical and horizontal.
    rest_wheel: f64,
    rest_hwheel: f64,
    /// High-resolution units not yet sent as a legacy notch.
    notches_wheel: i32,
    notches_hwheel: i32,
}

impl Pointer {
    /// Presses or releases a key or button, unless it's already in that state.
    pub(crate) fn key(&mut self, code: u16, pressed: bool, out: &mut Vec<RawEvent>) {
        if pressed == self.down.contains(&code) {
            return;
        }
        if pressed {
            self.down.push(code);
        } else {
            self.down.retain(|&down| down != code);
        }
        out.extend([
            RawEvent::new(EV_KEY, code, pressed.into()),
            RawEvent::REPORT,
        ]);
    }

    /// Releases every key and button held, so none sticks when what held it goes away.
    pub(crate) fn release_all(&mut self, out: &mut Vec<RawEvent>) {
        for code in std::mem::take(&mut self.down) {
            out.extend([RawEvent::new(EV_KEY, code, 0), RawEvent::REPORT]);
        }
    }

    /// Moves by `dx`, `dy` pixels and scrolls by `sx`, `sy` notches (down and right positive).
    /// Whole steps go out in one frame; the rest waits for the next motion.
    pub(crate) fn motion(&mut self, dx: f64, dy: f64, sx: f64, sy: f64, out: &mut Vec<RawEvent>) {
        let start = out.len();
        for (code, rest, amount) in [(REL_X, &mut self.rest_x, dx), (REL_Y, &mut self.rest_y, dy)] {
            let steps = whole(rest, amount);
            if steps != 0 {
                out.push(RawEvent::new(EV_REL, code, steps));
            }
        }
        // the wheel's positive direction is up, the stick's is down
        let wheels = [
            (
                REL_WHEEL_HI_RES,
                REL_WHEEL,
                &mut self.rest_wheel,
                &mut self.notches_wheel,
                -sy,
            ),
            (
                REL_HWHEEL_HI_RES,
                REL_HWHEEL,
                &mut self.rest_hwheel,
                &mut self.notches_hwheel,
                sx,
            ),
        ];
        for (hires, legacy, rest, notches, amount) in wheels {
            let units = whole(rest, amount * f64::from(NOTCH));
            if units == 0 {
                continue;
            }
            out.push(RawEvent::new(EV_REL, hires, units));
            *notches = notches.saturating_add(units);
            let whole_notches = *notches / NOTCH;
            if whole_notches != 0 {
                out.push(RawEvent::new(EV_REL, legacy, whole_notches));
                *notches -= whole_notches * NOTCH;
            }
        }
        if out.len() > start {
            out.push(RawEvent::REPORT);
        }
    }
}

/// Adds `amount` to `rest` and takes the whole part out, towards zero.
fn whole(rest: &mut f64, amount: f64) -> i32 {
    let total = *rest + amount;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a motion is at most a few hundred pixels or units; the cast saturates beyond i32"
    )]
    let steps = total.trunc() as i32;
    *rest = total - f64::from(steps);
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codes::{BTN_LEFT, KEY_UP};

    #[test]
    fn a_key_goes_down_and_up_once_each() {
        let mut pointer = Pointer::default();
        let mut out = Vec::new();
        pointer.key(BTN_LEFT, true, &mut out);
        pointer.key(BTN_LEFT, true, &mut out);
        pointer.key(BTN_LEFT, false, &mut out);
        pointer.key(BTN_LEFT, false, &mut out);
        assert_eq!(
            out,
            [
                RawEvent::new(EV_KEY, BTN_LEFT, 1),
                RawEvent::REPORT,
                RawEvent::new(EV_KEY, BTN_LEFT, 0),
                RawEvent::REPORT
            ]
        );
    }

    #[test]
    fn releasing_all_releases_what_is_down() {
        let mut pointer = Pointer::default();
        let mut out = Vec::new();
        pointer.key(BTN_LEFT, true, &mut out);
        pointer.key(KEY_UP, true, &mut out);
        out.clear();
        pointer.release_all(&mut out);
        assert_eq!(
            out,
            [
                RawEvent::new(EV_KEY, BTN_LEFT, 0),
                RawEvent::REPORT,
                RawEvent::new(EV_KEY, KEY_UP, 0),
                RawEvent::REPORT
            ]
        );
        out.clear();
        pointer.release_all(&mut out);
        assert_eq!(out, []);
    }

    #[test]
    fn fractions_of_a_pixel_add_up_over_motions() {
        let mut pointer = Pointer::default();
        let mut out = Vec::new();
        pointer.motion(0.4, -0.4, 0.0, 0.0, &mut out);
        assert_eq!(out, [], "nothing whole to send: {out:?}");
        pointer.motion(0.4, -0.4, 0.0, 0.0, &mut out);
        assert_eq!(out, []);
        pointer.motion(0.4, -0.4, 0.0, 0.0, &mut out);
        assert_eq!(
            out,
            [
                RawEvent::new(EV_REL, REL_X, 1),
                RawEvent::new(EV_REL, REL_Y, -1),
                RawEvent::REPORT
            ]
        );
    }

    #[test]
    fn scrolling_sends_high_resolution_units_and_a_legacy_notch_per_120() {
        let mut pointer = Pointer::default();
        let mut out = Vec::new();
        // the stick pushed up: the wheel turns up, which is positive
        pointer.motion(0.0, 0.0, 0.0, -0.5, &mut out);
        assert_eq!(
            out,
            [
                RawEvent::new(EV_REL, REL_WHEEL_HI_RES, 60),
                RawEvent::REPORT
            ]
        );
        out.clear();
        pointer.motion(0.0, 0.0, 0.0, -0.75, &mut out);
        assert_eq!(
            out,
            [
                RawEvent::new(EV_REL, REL_WHEEL_HI_RES, 90),
                RawEvent::new(EV_REL, REL_WHEEL, 1),
                RawEvent::REPORT
            ]
        );
        out.clear();
        // 30 units are left over: 90 more make the next notch
        pointer.motion(0.0, 0.0, 0.0, -0.75, &mut out);
        assert_eq!(
            out,
            [
                RawEvent::new(EV_REL, REL_WHEEL_HI_RES, 90),
                RawEvent::new(EV_REL, REL_WHEEL, 1),
                RawEvent::REPORT
            ]
        );
        out.clear();
        pointer.motion(0.0, 0.0, -1.0, 0.0, &mut out);
        assert_eq!(
            out,
            [
                RawEvent::new(EV_REL, REL_HWHEEL_HI_RES, -120),
                RawEvent::new(EV_REL, REL_HWHEEL, -1),
                RawEvent::REPORT
            ]
        );
    }
}
