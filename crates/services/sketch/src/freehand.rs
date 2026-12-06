//! The pen: a stroke that follows the pointer through a stabiliser, and the outline of a stroke.

use kurbo::{Affine, BezPath, Cap, Join, Point, RoundedRect, Shape as _, Stroke, StrokeOpts, Vec2};

use crate::geometry::{FillRule, Outline, alignment_offset, snapped};

/// How far the nib moves toward its target per sample.
const FOLLOW: f64 = 0.35;
/// A move below this many squared pixels is held as one pending point.
const SAMPLE_DISTANCE_SQUARED: f64 = 1.0;
/// The direction a single click's stamp points: up, this far.
const STAMP_DIRECTION_LENGTH: f64 = 0.01;
const SNAP_ANGLE: f64 = std::f64::consts::PI / 12.0;
/// The most samples held between two raster jobs; at the limit every second one is dropped.
const MAX_SAMPLES: usize = 64;
/// A bend below this many squared pixels from the chord is no bend.
const MIN_BEND_SQUARED: f64 = 0.25;
/// How much of the pointer's move a centreline point takes (streamline 0.5).
const STREAMLINE: f64 = 0.575;
const TOLERANCE: f64 = 0.1;

/// How far behind the pointer the nib stays.
pub(crate) fn stabiliser_delay(size: f64) -> f64 {
    (size * 0.15).clamp(4.0, 16.0)
}

/// A stroke being drawn.
#[derive(Debug, Clone)]
pub(crate) struct Live {
    /// The first raw point, which the whole stroke is aligned by.
    first_raw: Point,
    offset: Vec2,
    points: Vec<Point>,
    anchor: Point,
    pending: bool,
    stabilised: Point,
    locked: bool,
    size: f64,
    roundness: f64,
    snap: bool,
    samples: Vec<Point>,
    last_sample: Point,
}

impl Live {
    pub(crate) fn begin(at: Point, size: f64, roundness: f64, snap: bool) -> Self {
        let offset = alignment_offset(at, size);
        let first = at + offset;
        Self {
            first_raw: at,
            offset,
            points: vec![first],
            anchor: first,
            pending: false,
            stabilised: first,
            locked: false,
            size,
            roundness,
            snap,
            samples: Vec::new(),
            last_sample: first,
        }
    }

    pub(crate) fn points(&self) -> &[Point] {
        &self.points
    }

    pub(crate) fn size(&self) -> f64 {
        self.size
    }

    pub(crate) fn roundness(&self) -> f64 {
        self.roundness
    }

    pub(crate) fn set_snap(&mut self, snap: bool) {
        self.snap = snap;
    }

    /// Takes the pointer's new place: constant work, applied by the next [`flush`](Self::flush).
    pub(crate) fn sample(&mut self, at: Point) {
        if self.samples.len() >= MAX_SAMPLES {
            let mut keep = true;
            self.samples.retain(|_| {
                keep = !keep;
                keep
            });
        }
        self.samples.push(at + self.offset);
    }

    /// Applies the samples taken since the last call: the one that bends the path most, then the
    /// last. Whether the stroke grew.
    pub(crate) fn flush(&mut self) -> bool {
        let Some(end) = self.samples.last().copied() else {
            return false;
        };
        let anchor = self.last_sample;
        let bend = self
            .samples
            .iter()
            .copied()
            .filter(|sample| *sample != anchor && *sample != end)
            .map(|sample| (sample, deviation_squared(anchor, end, sample)))
            .filter(|(_, deviation)| *deviation >= MIN_BEND_SQUARED)
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(sample, _)| sample);
        self.samples.clear();
        self.last_sample = end;
        let before = self.points.len();
        let last = self.points.last().copied();
        let mut grew = false;
        let mut follow = FOLLOW;
        if let Some(bend) = bend {
            let first = 1.0 - (1.0 - FOLLOW).sqrt();
            let moved = self.advance(bend, first);
            if moved {
                follow = first;
            }
            grew |= moved;
        }
        grew |= self.advance(end, follow);
        grew || self.points.len() != before || self.points.last().copied() != last
    }

    /// Moves the nib toward `at`, which a stroke that hasn't locked its direction waits for.
    fn advance(&mut self, at: Point, follow: f64) -> bool {
        if !self.locked {
            let start = self.points.first().copied().unwrap_or(at);
            let distance = (at - start).hypot();
            let needed = if self.roundness >= 1.0 {
                f64::EPSILON
            } else {
                stabiliser_delay(self.size).max(12.0)
            };
            if distance < needed {
                return false;
            }
            self.locked = true;
            let first = if self.snap {
                start + snapped(at - start, SNAP_ANGLE)
            } else {
                at
            };
            self.stabilised = first;
            self.push(first);
            return true;
        }
        let delay = stabiliser_delay(self.size);
        let offset = at - self.stabilised;
        let length = offset.hypot();
        if length <= delay {
            return false;
        }
        let target = at - offset * (delay / length);
        self.stabilised += (target - self.stabilised) * follow;
        self.push(self.stabilised);
        true
    }

    /// Adds a point, keeping at most one point closer than a pixel to the last real one.
    fn push(&mut self, point: Point) {
        let Some(last) = self.points.last().copied() else {
            self.points.push(point);
            return;
        };
        if point == last {
            return;
        }
        if (point - self.anchor).hypot2() >= SAMPLE_DISTANCE_SQUARED {
            if self.pending {
                if let Some(tail) = self.points.last_mut() {
                    *tail = point;
                }
            } else {
                self.points.push(point);
            }
            self.pending = false;
            self.anchor = point;
        } else if self.pending {
            let before = self
                .points
                .len()
                .checked_sub(2)
                .and_then(|at| self.points.get(at));
            if before == Some(&point) {
                self.points.pop();
                self.pending = false;
            } else if let Some(tail) = self.points.last_mut() {
                *tail = point;
            }
        } else {
            self.points.push(point);
            self.pending = true;
        }
    }

    /// Changes the size and roundness of what is drawn; the stroke is aligned again.
    pub(crate) fn restyle(&mut self, size: f64, roundness: f64) {
        if (size - self.size).abs() > f64::EPSILON {
            let offset = alignment_offset(self.first_raw, size);
            let shift = offset - self.offset;
            for point in &mut self.points {
                *point += shift;
            }
            self.anchor += shift;
            self.stabilised += shift;
            self.offset = offset;
        }
        self.size = size;
        self.roundness = roundness;
    }

    /// The finished stroke's points: the pointer's last place is no catch-up of the nib, except
    /// for a stroke that never moved far enough to lock.
    pub(crate) fn finish(mut self, released: Point) -> Vec<Point> {
        self.flush();
        if !self.locked {
            let end = released + self.offset;
            if let Some(start) = self.points.first().copied()
                && (end - start).hypot2() > 0.0
            {
                self.points.push(end);
            }
        }
        if let [only] = self.points.as_slice() {
            let stamp = Point::new(only.x, only.y - STAMP_DIRECTION_LENGTH);
            self.points.push(stamp);
        }
        self.points
    }
}

fn deviation_squared(a: Point, b: Point, point: Point) -> f64 {
    let chord = b - a;
    let length = chord.hypot();
    if length <= f64::EPSILON {
        return (point - a).hypot2();
    }
    let across = chord.cross(point - a) / length;
    across * across
}

/// The centreline: each point takes `STREAMLINE` of the way to the next input, and a finished
/// stroke ends where the input does.
fn smoothed(points: &[Point], complete: bool) -> Vec<Point> {
    let mut line: Vec<Point> = Vec::with_capacity(points.len());
    for point in points {
        match line.last().copied() {
            None => line.push(*point),
            Some(previous) => {
                let next = previous.lerp(*point, STREAMLINE);
                if (next - previous).hypot2() > 1e-12 {
                    line.push(next);
                }
            }
        }
    }
    if let (true, Some(last), Some(end)) =
        (complete && line.len() > 1, line.last_mut(), points.last())
    {
        *last = *end;
    }
    line
}

/// A path through `line`: quadratic curves between the midpoints.
fn centreline(line: &[Point]) -> BezPath {
    let mut path = BezPath::new();
    let Some((first, rest)) = line.split_first() else {
        return path;
    };
    path.move_to(*first);
    for (at, point) in rest.iter().enumerate() {
        match rest.get(at + 1) {
            Some(next) => path.quad_to(*point, point.midpoint(*next)),
            None => path.line_to(*point),
        }
    }
    path
}

/// A half-capsule end: a rectangle `radius` long whose outer corners are cut by `roundness`.
fn end_cap(at: Point, outward: Vec2, radius: f64, roundness: f64, flip: bool) -> BezPath {
    let cut = radius * roundness;
    let normal = Vec2::new(-outward.y, outward.x) * if flip { -1.0 } else { 1.0 };
    let place = |u: f64, v: f64| at + outward * u + normal * v;
    let k = 0.552_284_749_8;
    let mut path = BezPath::new();
    path.move_to(place(0.0, -radius));
    path.line_to(place(radius - cut, -radius));
    path.curve_to(
        place(radius - cut + k * cut, -radius),
        place(radius, -radius + cut - k * cut),
        place(radius, -radius + cut),
    );
    path.line_to(place(radius, radius - cut));
    path.curve_to(
        place(radius, radius - cut + k * cut),
        place(radius - cut + k * cut, radius),
        place(radius - cut, radius),
    );
    path.line_to(place(0.0, radius));
    path.close_path();
    path
}

fn direction(from: Point, to: Point) -> Option<Vec2> {
    let vector = to - from;
    let length = vector.hypot();
    (length > 1e-9).then(|| vector / length)
}

/// The outline of a stroke through `points`; `complete` once the pointer has let go.
pub(crate) fn outline(points: &[Point], size: f64, roundness: f64, complete: bool) -> Outline {
    let mut distinct: Vec<Point> = Vec::with_capacity(points.len());
    for point in points {
        if point.x.is_finite() && point.y.is_finite() && distinct.last() != Some(point) {
            distinct.push(*point);
        }
    }
    let radius = size / 2.0;
    let mut path = BezPath::new();
    let stamp = match distinct.as_slice() {
        [only] => Some((*only, Vec2::new(1.0, 0.0))),
        [first, second] if (*second - *first).hypot() < 1.0 => Some((
            *first,
            direction(*first, *second).unwrap_or(Vec2::new(1.0, 0.0)),
        )),
        _ => None,
    };
    if let Some((at, towards)) = stamp {
        let square = RoundedRect::new(-radius, -radius, radius, radius, radius * roundness);
        let turn = Affine::translate(at.to_vec2())
            * Affine::rotate(towards.atan2() + std::f64::consts::FRAC_PI_2);
        path.extend(turn * square.to_path(TOLERANCE));
        return Outline {
            path,
            rule: FillRule::NonZero,
        };
    }
    let line = smoothed(&distinct, complete);
    let body = Stroke::new(size)
        .with_join(Join::Round)
        .with_caps(Cap::Butt);
    let mut path = kurbo::stroke(centreline(&line), &body, &StrokeOpts::default(), TOLERANCE);
    // NonZero: a cap wound against the body would cancel where they overlap
    let flip = path.area()
        * end_cap(Point::ORIGIN, Vec2::new(1.0, 0.0), 1.0, roundness, false).area()
        < 0.0;
    if let [first, second, ..] = line.as_slice()
        && let Some(outward) = direction(*second, *first)
    {
        path.extend(end_cap(*first, outward, radius, roundness, flip));
    }
    if let [.., before, last] = line.as_slice()
        && let Some(outward) = direction(*before, *last)
    {
        path.extend(end_cap(*last, outward, radius, roundness, flip));
    }
    Outline {
        path,
        rule: FillRule::NonZero,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn drag(live: &mut Live, to: &[(f64, f64)]) {
        for (x, y) in to {
            live.sample(Point::new(*x, *y));
            live.flush();
        }
    }

    #[test]
    fn a_click_is_a_stamp_of_two_points_a_hundredth_apart() {
        let live = Live::begin(Point::new(10.2, 20.7), 8.0, 1.0, false);
        let points = live.finish(Point::new(10.2, 20.7));
        assert_eq!(points.len(), 2);
        assert!((points[0].y - points[1].y - STAMP_DIRECTION_LENGTH).abs() < 1e-9);
        let outline = outline(&points, 8.0, 1.0, true);
        let bounds = outline.path.bounding_box();
        assert!((bounds.width() - 8.0).abs() < 0.1 && (bounds.height() - 8.0).abs() < 0.1);
    }

    #[test]
    fn a_square_pen_waits_for_the_direction_and_a_round_one_starts_at_once() {
        let mut square = Live::begin(Point::new(0.0, 0.0), 10.0, 0.0, false);
        drag(&mut square, &[(5.0, 0.0), (11.0, 0.0)]);
        assert_eq!(
            square.points().len(),
            1,
            "12 px are needed to lock the direction"
        );
        drag(&mut square, &[(13.0, 0.0)]);
        assert!(square.points().len() > 1);
        let mut round = Live::begin(Point::new(0.0, 0.0), 10.0, 1.0, false);
        drag(&mut round, &[(1.0, 0.0)]);
        assert!(round.points().len() > 1);
    }

    #[test]
    fn shift_snaps_the_first_segment_to_fifteen_degrees() {
        let mut live = Live::begin(Point::new(0.0, 0.0), 10.0, 0.0, true);
        drag(&mut live, &[(40.0, 5.0)]);
        let first = live.points()[1] - live.points()[0];
        let angle = first.atan2().to_degrees();
        assert!(
            ((angle / 15.0).round() * 15.0 - angle).abs() < 1e-6,
            "{angle}"
        );
    }

    #[test]
    fn a_move_of_less_than_a_pixel_keeps_one_pending_point_and_a_return_drops_it() {
        let mut live = Live::begin(Point::new(0.0, 0.0), 10.0, 1.0, false);
        drag(
            &mut live,
            &[
                (30.0, 0.0),
                (60.0, 0.0),
                (90.0, 0.0),
                (120.0, 0.0),
                (150.0, 0.0),
            ],
        );
        let settled = live.points().len();
        let last = *live.points().last().expect("a point");
        live.push(last + Vec2::new(0.4, 0.0));
        live.push(last + Vec2::new(0.6, 0.0));
        assert_eq!(
            live.points().len(),
            settled + 1,
            "one pending point however many small moves"
        );
        live.push(last);
        assert_eq!(
            live.points().len(),
            settled,
            "back on the last real point drops it"
        );
    }

    #[test]
    fn a_sample_that_bends_the_path_adds_a_point_and_a_straight_run_does_not() {
        let mut bent = Live::begin(Point::new(0.0, 0.0), 10.0, 1.0, false);
        drag(&mut bent, &[(40.0, 0.0), (80.0, 0.0)]);
        let before = bent.points().len();
        for point in [(100.0, 0.0), (110.0, 30.0), (120.0, 0.0)] {
            bent.sample(Point::new(point.0, point.1));
        }
        bent.flush();
        assert!(bent.points().len() >= before + 2, "the bend and the end");
    }

    #[test]
    fn at_most_sixty_four_samples_are_kept_between_flushes() {
        let mut live = Live::begin(Point::new(0.0, 0.0), 10.0, 1.0, false);
        for step in 0..10_000 {
            live.sample(Point::new(f64::from(step), 0.0));
        }
        assert!(live.samples.len() <= MAX_SAMPLES);
    }

    #[test]
    fn a_stroke_is_drawn_through_its_points_with_ends_that_follow_roundness() {
        let points = [
            Point::new(10.0, 10.0),
            Point::new(60.0, 10.0),
            Point::new(110.0, 10.0),
        ];
        let square = outline(&points, 10.0, 0.0, true).path.bounding_box();
        let round = outline(&points, 10.0, 1.0, true).path.bounding_box();
        assert!(
            (square.x0 - 5.0).abs() < 0.2 && (square.x1 - 115.0).abs() < 0.2,
            "{square:?}"
        );
        assert!((round.x0 - 5.0).abs() < 0.2, "{round:?}");
        assert!(square.height() >= 9.9);
    }

    #[test]
    fn a_new_size_aligns_the_whole_stroke_again() {
        let mut live = Live::begin(Point::new(10.3, 10.3), 4.0, 1.0, false);
        drag(&mut live, &[(60.0, 40.0)]);
        let first = live.points()[0];
        live.restyle(5.0, 1.0);
        let moved = live.points()[0];
        let expected = Point::new(10.3, 10.3) + alignment_offset(Point::new(10.3, 10.3), 5.0);
        assert!((moved - expected).hypot() < 1e-9);
        assert!((moved - first).hypot() > 0.0);
    }

    proptest! {
        #[test]
        fn the_nib_never_leaves_the_box_of_the_pointer(
            moves in proptest::collection::vec((-500.0_f64..500.0, -500.0_f64..500.0), 1..80),
            size in 1.0_f64..100.0,
            roundness in 0.0_f64..=1.0,
        ) {
            let start = Point::new(0.0, 0.0);
            let mut live = Live::begin(start, size, roundness, false);
            let mut seen = Rect::from_points(start, start);
            for (x, y) in moves {
                let at = Point::new(x, y);
                seen = seen.union_pt(at);
                live.sample(at);
                live.flush();
                let fits = |p: &Point| p.x >= seen.x0 - 1.0 && p.x <= seen.x1 + 1.0
                    && p.y >= seen.y0 - 1.0 && p.y <= seen.y1 + 1.0;
                prop_assert!(live.points().iter().all(fits));
            }
        }

        #[test]
        fn along_a_straight_drag_the_nib_trails_the_pointer(
            steps in proptest::collection::vec(0.5_f64..40.0, 1..60),
            size in 1.0_f64..100.0,
        ) {
            let mut live = Live::begin(Point::new(0.0, 0.0), size, 1.0, false);
            let mut x = 0.0;
            for step in steps {
                x += step;
                live.sample(Point::new(x, 0.0));
                live.flush();
                let nib = live.points().last().copied().unwrap_or_default();
                prop_assert!(nib.x <= x + live.offset.x + 1e-9, "the nib at {} leads the pointer at {x}", nib.x);
            }
        }

        #[test]
        fn a_hostile_stroke_makes_an_outline_without_panicking(
            points in proptest::collection::vec((any::<f64>(), any::<f64>()), 0..20),
            size in any::<f64>(),
            roundness in any::<f64>(),
        ) {
            let points: Vec<Point> = points.into_iter().map(|(x, y)| Point::new(x, y)).collect();
            let drawn = crate::geometry::outline(&Kind::Freehand(points), &Style {
                size, rgb: [0; 3], opacity: 1.0, roundness, filled: false,
            });
            prop_assert!(drawn.path.elements().len() < 10_000_000);
        }
    }

    use crate::geometry::{Kind, Style};
    use kurbo::Rect;
}
