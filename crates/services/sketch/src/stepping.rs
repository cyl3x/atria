//! Property stepping: the value a number of steps reaches with stops in the way, and the steps a
//! scroll makes.

use std::time::{Duration, Instant};

/// The value after stepping, and whether it stopped at a stop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Stepped {
    pub value: f64,
    pub hit_stop: bool,
}

/// `value` after `steps` steps of `increment`, within `min` to `max`.
///
/// The default and each of `stops` hold the value: a step that would pass one ends on it. A value
/// off the grid that starts at the default first moves onto it.
pub(crate) fn stepped_with_stops(
    value: f64,
    default: f64,
    count: i32,
    increment: f64,
    (min, max): (f64, f64),
    held: &[f64],
) -> Stepped {
    if !(value.is_finite() && increment.is_finite() && increment > 0.0) || count == 0 {
        return Stepped {
            value,
            hit_stop: false,
        };
    }
    let steps = f64::from(count);
    let same = |a: f64, b: f64| (a - b).abs() < increment * 1e-6;
    let on_stop = same(value, default) || held.iter().any(|stop| same(*stop, value));
    let target = if on_stop {
        (value + steps * increment).clamp(min, max)
    } else {
        let offset = (value - default) / increment;
        let aligned = if steps > 0.0 {
            (offset + 1e-4).floor()
        } else {
            (offset - 1e-4).ceil()
        };
        (default + (aligned + steps) * increment).clamp(min, max)
    };
    let tolerance = increment * 1e-4;
    let all = held.iter().copied().chain(std::iter::once(default));
    let stop = if target > value {
        all.filter(|stop| *stop > value && *stop <= target + tolerance)
            .min_by(f64::total_cmp)
    } else if target < value {
        all.filter(|stop| *stop < value && *stop >= target - tolerance)
            .max_by(f64::total_cmp)
    } else {
        None
    };
    Stepped {
        value: stop.unwrap_or(target),
        hit_stop: stop.is_some(),
    }
}

/// Where a scroll comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Wheel,
    Finger,
    Continuous,
}

/// Scroll pixels that make a step: a wheel notch is 60, a finger's slide 10.
const WHEEL_NOTCH: f64 = 60.0;
const FINGER_STEP: f64 = 10.0;
/// A scroll that pauses this long starts again.
const BURST_TIMEOUT: Duration = Duration::from_millis(100);
const GAIN_SAMPLES: usize = 3;

/// The steps scroll events make: quantised, accelerated for a wheel, and held at a stop.
#[derive(Debug, Default)]
pub(crate) struct Scroller {
    remainder: f64,
    last: Option<Instant>,
    intervals: Vec<Duration>,
    direction: i8,
    modifiers: u8,
    blocked: bool,
}

impl Scroller {
    /// The signed steps of one event (positive: scrolling up, which increases) at `now`; zero while
    /// the scroll is held at a stop.
    pub(crate) fn steps(
        &mut self,
        delta: f64,
        source: Source,
        stopped: bool,
        modifiers: u8,
        now: Instant,
    ) -> i32 {
        let delta = if delta.is_finite() { delta } else { 0.0 };
        let direction = if delta < 0.0 {
            1
        } else if delta > 0.0 {
            -1
        } else {
            0
        };
        let paused = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) > BURST_TIMEOUT);
        let reversed = direction != 0 && self.direction != 0 && direction != self.direction;
        if paused || reversed || modifiers != self.modifiers {
            self.intervals.clear();
            self.blocked = false;
            if reversed || modifiers != self.modifiers {
                self.remainder = 0.0;
            }
        } else if let Some(last) = self.last {
            self.intervals.push(now.saturating_duration_since(last));
            if self.intervals.len() > GAIN_SAMPLES {
                self.intervals.remove(0);
            }
        }
        if direction != 0 {
            self.direction = direction;
        }
        self.modifiers = modifiers;
        self.last = Some(now);
        if stopped {
            self.blocked = false;
            self.remainder = 0.0;
            self.intervals.clear();
            self.last = None;
        }
        if self.blocked {
            self.remainder = 0.0;
            return 0;
        }
        let units = match source {
            Source::Wheel => -delta / WHEEL_NOTCH * self.gain(),
            Source::Finger | Source::Continuous => -delta / FINGER_STEP,
        };
        let total = self.remainder + units;
        let steps = total.trunc();
        self.remainder = total - steps;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a scroll delta is far below i32"
        )]
        {
            steps.clamp(-1000.0, 1000.0) as i32
        }
    }

    /// Holds the scroll until a pause, a reversal, a modifier change or its end.
    pub(crate) fn block(&mut self) {
        self.blocked = true;
        self.remainder = 0.0;
    }

    fn gain(&self) -> f64 {
        if self.intervals.is_empty() {
            return 1.0;
        }
        let total: f64 = self.intervals.iter().map(Duration::as_secs_f64).sum();
        let average = total / f64::from(u32::try_from(self.intervals.len()).unwrap_or(1));
        (11.5 * (1.0 + 12.0 * average).powi(-3)).clamp(1.0, 8.0)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const RANGE: (f64, f64) = (1.0, 100.0);

    fn at(now: Instant, milliseconds: u64) -> Instant {
        now + Duration::from_millis(milliseconds)
    }

    #[test]
    fn steps_move_by_the_increment_and_stop_at_the_default() {
        let up = |value, steps| stepped_with_stops(value, 5.0, steps, 1.0, RANGE, &[]);
        assert_eq!(
            up(3.0, 1),
            Stepped {
                value: 4.0,
                hit_stop: false
            }
        );
        assert_eq!(
            up(4.0, 3),
            Stepped {
                value: 5.0,
                hit_stop: true
            },
            "the default holds"
        );
        assert_eq!(
            up(5.0, 3),
            Stepped {
                value: 8.0,
                hit_stop: false
            },
            "from the default it goes on"
        );
        assert_eq!(
            up(7.0, -4),
            Stepped {
                value: 5.0,
                hit_stop: true
            }
        );
        assert_eq!(up(99.5, 5).value, 100.0, "the range clamps");
    }

    #[test]
    fn a_value_off_the_grid_moves_onto_it_first() {
        let moved = stepped_with_stops(5.4, 5.0, 1, 1.0, RANGE, &[]);
        assert_eq!(moved.value, 6.0);
        let down = stepped_with_stops(5.4, 5.0, -1, 1.0, RANGE, &[]);
        assert_eq!(down.value, 5.0);
        assert!(down.hit_stop);
    }

    #[test]
    fn a_configured_stop_holds_like_the_default() {
        let stops = [20.0];
        let reached = stepped_with_stops(18.0, 5.0, 10, 1.0, RANGE, &stops);
        assert_eq!(
            reached,
            Stepped {
                value: 20.0,
                hit_stop: true
            }
        );
        let beyond = stepped_with_stops(20.0, 5.0, 3, 1.0, RANGE, &stops);
        assert_eq!(beyond.value, 23.0);
    }

    #[test]
    fn a_wheel_notch_is_sixty_pixels_and_a_slide_ten_with_the_remainder_kept() {
        let mut scroller = Scroller::default();
        let now = Instant::now();
        assert_eq!(scroller.steps(-60.0, Source::Wheel, false, 0, now), 1);
        assert_eq!(
            scroller.steps(60.0, Source::Wheel, false, 0, at(now, 500)),
            -1
        );
        let mut finger = Scroller::default();
        assert_eq!(finger.steps(-4.0, Source::Finger, false, 0, now), 0);
        assert_eq!(finger.steps(-4.0, Source::Finger, false, 0, at(now, 8)), 0);
        assert_eq!(
            finger.steps(-4.0, Source::Finger, false, 0, at(now, 16)),
            1,
            "12 px so far"
        );
        assert_eq!(
            finger.steps(-9.0, Source::Continuous, false, 0, at(now, 24)),
            1,
            "2 + 9 px"
        );
    }

    #[test]
    fn a_quick_wheel_steps_more_and_a_pause_starts_again() {
        let mut scroller = Scroller::default();
        let now = Instant::now();
        let mut total = 0;
        for tick in 0..8 {
            total += scroller.steps(-60.0, Source::Wheel, false, 0, at(now, tick * 10));
        }
        assert!(total > 8, "acceleration: {total} steps for 8 notches");
        assert_eq!(
            scroller.steps(-60.0, Source::Wheel, false, 0, at(now, 2000)),
            1
        );
    }

    #[test]
    fn a_blocked_scroll_waits_for_a_pause_a_reversal_a_modifier_change_or_its_end() {
        let now = Instant::now();
        let blocked = || {
            let mut scroller = Scroller::default();
            scroller.steps(-60.0, Source::Wheel, false, 0, now);
            scroller.block();
            scroller
        };
        let mut scroller = blocked();
        assert_eq!(
            scroller.steps(-60.0, Source::Wheel, false, 0, at(now, 50)),
            0
        );
        assert_eq!(
            scroller.steps(-60.0, Source::Wheel, false, 0, at(now, 100)),
            0
        );
        assert_eq!(
            scroller.steps(-60.0, Source::Wheel, false, 0, at(now, 400)),
            1,
            "a pause"
        );
        assert_eq!(
            blocked().steps(60.0, Source::Wheel, false, 0, at(now, 50)),
            -1,
            "a reversal"
        );
        assert_eq!(
            blocked().steps(-60.0, Source::Wheel, false, 4, at(now, 50)),
            1,
            "a modifier"
        );
        let mut ended = blocked();
        assert_eq!(ended.steps(0.0, Source::Finger, true, 0, at(now, 50)), 0);
        assert_eq!(
            ended.steps(-60.0, Source::Wheel, false, 0, at(now, 60)),
            1,
            "after the end"
        );
    }

    #[test]
    fn a_hostile_delta_makes_no_steps() {
        let mut scroller = Scroller::default();
        let now = Instant::now();
        assert_eq!(scroller.steps(f64::NAN, Source::Wheel, false, 0, now), 0);
        assert_eq!(
            scroller.steps(f64::INFINITY, Source::Finger, false, 0, now),
            0
        );
        assert!(scroller.steps(-1e300, Source::Finger, false, 0, now).abs() <= 1000);
    }

    proptest! {
        #[test]
        fn stepping_never_passes_a_stop(
            value in 1.0_f64..=100.0,
            default in 1.0_f64..=100.0,
            stops in proptest::collection::vec(1.0_f64..=100.0, 0..6),
            steps in -40_i32..=40,
            increment in 0.01_f64..=10.0,
        ) {
            let stepped = stepped_with_stops(value, default, steps, increment, RANGE, &stops);
            prop_assert!((RANGE.0..=RANGE.1).contains(&stepped.value));
            let (low, high) = (value.min(stepped.value), value.max(stepped.value));
            for stop in stops.iter().chain(std::iter::once(&default)) {
                prop_assert!(!(*stop > low + 1e-9 && *stop < high - 1e-9),
                    "{value} to {} passes {stop}", stepped.value);
            }
            if steps > 0 { prop_assert!(stepped.value >= value - 1e-9 || value > RANGE.1); }
            if steps < 0 { prop_assert!(stepped.value <= value + 1e-9 || value < RANGE.0); }
        }
    }
}
