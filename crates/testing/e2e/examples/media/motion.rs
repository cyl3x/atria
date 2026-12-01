//! What a person's hand does with a pointer and a keyboard: a glide from one point to another and
//! the uneven pace of typing. Both are deterministic, so a run repeats.

use std::time::Duration;

/// The pointer's route between two points of the layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Glide {
    from: (i32, i32),
    to: (i32, i32),
    pub(crate) millis: u64,
    /// The sideways bulge in the middle of the route, in pixels, signed.
    bulge: f64,
}

/// The time of the shortest and of the longest glide, in milliseconds; the longest is across
/// [`ACROSS`] pixels, about a 1080p screen.
const NEAR: u64 = 250;
const FAR: u64 = 650;
const ACROSS: f64 = 2000.0;
/// The bulge as a fraction of the distance.
const CURVE: f64 = 0.06;

/// `duration` at `pace` times the speed: a pace of 1.2 takes a sixth less time.
pub(crate) fn faster(duration: Duration, pace: f64) -> Duration {
    duration.div_f64(pace)
}

impl Glide {
    /// The same route at `pace` times the speed.
    pub(crate) fn faster(self, pace: f64) -> Self {
        Self {
            millis: u64::try_from(faster(Duration::from_millis(self.millis), pace).as_millis())
                .unwrap_or(u64::MAX),
            ..self
        }
    }

    /// A glide of `millis`, or of a time that grows with the distance.
    pub(crate) fn new(from: (i32, i32), to: (i32, i32), millis: Option<u64>) -> Self {
        let distance = distance(from, to);
        let reach = (distance / ACROSS).min(1.0);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a duration of at most a second"
        )]
        let default = NEAR + (f64::from(u32::try_from(FAR - NEAR).unwrap_or(0)) * reach) as u64;
        // the side it bulges to follows from the two points, so a route and its repeat match
        let side = if (i64::from(from.0) * 31
            + i64::from(from.1) * 17
            + i64::from(to.0) * 13
            + i64::from(to.1) * 7)
            % 2
            == 0
        {
            1.0
        } else {
            -1.0
        };
        Self {
            from,
            to,
            millis: millis.unwrap_or(default),
            bulge: side * CURVE * distance,
        }
    }

    pub(crate) fn is_still(&self) -> bool {
        distance(self.from, self.to) < 2.0
    }

    /// Where the pointer is `elapsed` milliseconds in: eased at both ends (minimum jerk), on a
    /// slight curve, and exactly on the target from `millis` on.
    pub(crate) fn at(&self, elapsed: u64) -> (i32, i32) {
        if elapsed >= self.millis || self.millis == 0 {
            return self.to;
        }
        #[expect(clippy::cast_precision_loss, reason = "a few seconds in milliseconds")]
        let tau = elapsed as f64 / self.millis as f64;
        let eased = tau * tau * tau * (10.0 - 15.0 * tau + 6.0 * tau * tau);
        let (dx, dy) = (
            f64::from(self.to.0 - self.from.0),
            f64::from(self.to.1 - self.from.1),
        );
        let length = dx.hypot(dy).max(1.0);
        // the unit normal of the line, scaled by a bulge that is zero at both ends
        let sideways = self.bulge * (std::f64::consts::PI * eased).sin();
        let x = f64::from(self.from.0) + dx * eased - dy / length * sideways;
        let y = f64::from(self.from.1) + dy * eased + dx / length * sideways;
        #[expect(clippy::cast_possible_truncation, reason = "a point on a screen")]
        (x.round() as i32, y.round() as i32)
    }
}

fn distance(from: (i32, i32), to: (i32, i32)) -> f64 {
    f64::from(to.0 - from.0).hypot(f64::from(to.1 - from.1))
}

/// The pause after each character of `text`, around `millis` apart: between 60 % and 140 % of it,
/// from a seed that `text` fixes.
pub(crate) fn typing_pauses(millis: u64, text: &str) -> Vec<u64> {
    let mut state = text.bytes().fold(0x9E37_79B9_7F4A_7C15_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3)
    });
    text.chars()
        .map(|_character| {
            // xorshift64
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            millis * (60 + state % 81) / 100
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glide_starts_and_ends_exactly_on_its_points() {
        for (from, to) in [
            ((0, 0), (1919, 1079)),
            ((500, 20), (40, 900)),
            ((7, 7), (8, 7)),
        ] {
            let glide = Glide::new(from, to, None);
            assert_eq!(glide.at(0), from);
            assert_eq!(glide.at(glide.millis), to);
            assert_eq!(glide.at(glide.millis + 500), to);
        }
    }

    #[test]
    fn a_glide_is_eased_and_slow_at_both_ends() {
        let glide = Glide::new((0, 0), (1000, 0), Some(400));
        let step = |from: u64, to: u64| (glide.at(to).0 - glide.at(from).0).abs();
        // the first and last tenth cover little, the middle tenth the most
        assert!(step(0, 40) < 20, "{}", step(0, 40));
        assert!(step(360, 400) < 20, "{}", step(360, 400));
        assert!(step(180, 220) > 80, "{}", step(180, 220));
        // and it never goes back
        let xs: Vec<i32> = (0..=400).step_by(10).map(|at| glide.at(at).0).collect();
        assert!(xs.windows(2).all(|pair| pair[0] <= pair[1]), "{xs:?}");
    }

    #[test]
    fn a_glide_leaves_the_straight_line_between_its_ends() {
        let glide = Glide::new((100, 100), (1100, 100), Some(400));
        assert!((0..=400).any(|at| (glide.at(at).1 - 100).abs() > 10));
        assert_eq!(glide.at(400), (1100, 100));
    }

    #[test]
    fn a_glide_takes_longer_across_more_distance() {
        let near = Glide::new((0, 0), (60, 0), None).millis;
        let far = Glide::new((0, 0), (1919, 1079), None).millis;
        assert!((250..300).contains(&near), "{near}");
        assert!((600..=650).contains(&far), "{far}");
        assert_eq!(Glide::new((0, 0), (500, 0), Some(90)).millis, 90);
    }

    #[test]
    fn a_pace_divides_every_duration() {
        assert_eq!(
            faster(Duration::from_millis(1200), 1.2),
            Duration::from_millis(1000)
        );
        assert_eq!(
            faster(Duration::from_millis(90), 1.0),
            Duration::from_millis(90)
        );
        let glide = Glide::new((0, 0), (1000, 0), Some(600));
        assert_eq!(glide.faster(1.2).millis, 500);
        assert_eq!(glide.faster(1.2).at(500), (1000, 0));
    }

    #[test]
    fn a_glide_repeats_exactly() {
        let route = |glide: Glide| (0..=400).map(|at| glide.at(at)).collect::<Vec<_>>();
        assert_eq!(
            route(Glide::new((3, 9), (800, 450), None)),
            route(Glide::new((3, 9), (800, 450), None))
        );
    }

    #[test]
    fn typing_is_uneven_and_repeats() {
        let pauses = typing_pauses(100, "atria --config");
        assert_eq!(pauses, typing_pauses(100, "atria --config"));
        assert_ne!(pauses, typing_pauses(100, "atria --confix"));
        assert_eq!(pauses.len(), 14);
        assert!(pauses.iter().all(|pause| (60..=140).contains(pause)));
        assert!(pauses.iter().any(|pause| *pause != pauses[0]));
    }
}
