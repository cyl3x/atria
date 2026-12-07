//! Selecting: what a point hits, the handles of an element and the kind that dragging a handle
//! makes. Plain functions of the element and the points.

use std::sync::Arc;

use kurbo::{Point, Rect, Vec2};

use crate::document::Element;
use crate::geometry::{self, Kind};
use crate::text::Text;

/// How far from an element's filled outline a point still hits it, in logical pixels.
pub(crate) const HIT_SLOP: f64 = 5.0;
/// How far the selection outline stands off the element's bounds.
pub(crate) const OUTLINE_GAP: f64 = 4.0;
/// How near a point must be to a dot handle to take it.
pub(crate) const HANDLE_RADIUS: f64 = 9.0;
/// How near a point must be to the outline to take one of its handles.
pub(crate) const OUTLINE_REACH: f64 = 5.0;

/// The least and the most a text's scale may be stretched to.
const MIN_STRETCH: f64 = 0.05;
const MAX_STRETCH: f64 = 100.0;

/// A side of a box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Low,
    High,
}

impl Side {
    fn other(self) -> Self {
        match self {
            Self::Low => Self::High,
            Self::High => Self::Low,
        }
    }

    fn pick(self, low: f64, high: f64) -> f64 {
        match self {
            Self::Low => low,
            Self::High => high,
        }
    }
}

/// Something on a selected element that a drag takes hold of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Handle {
    /// An end of a line or an arrow: 0 is where it starts.
    Endpoint(usize),
    /// A corner of a triangle.
    Vertex(usize),
    /// An edge (one side) or a corner (both) of the outline of a box.
    Outline { x: Option<Side>, y: Option<Side> },
}

/// Whether `point` is on `element`, within the slop: its filled outline, so the inside of a
/// hollow shape is not.
pub(crate) fn hit(element: &Element, point: Point) -> bool {
    element.bounds.inflate(HIT_SLOP, HIT_SLOP).contains(point)
        && geometry::swept(&element.contours, element.rule, point, point, HIT_SLOP)
}

/// The rectangle drawn around a selected element.
pub(crate) fn outline(element: &Element) -> Rect {
    element.bounds.inflate(OUTLINE_GAP, OUTLINE_GAP)
}

/// The dots drawn for the element's handles; none for the kinds whose outline is the handle.
pub(crate) fn dots(element: &Element) -> Vec<Point> {
    match &element.kind {
        Kind::Segment { from, to, .. } => vec![*from, *to],
        Kind::Triangle(vertices) => (0..3)
            .map(|at| geometry::rendered_vertex(vertices, at, element.style.roundness))
            .collect(),
        _ => Vec::new(),
    }
}

fn nearest(points: &[Point], point: Point) -> Option<usize> {
    points
        .iter()
        .enumerate()
        .map(|(at, p)| (at, (*p - point).hypot()))
        .filter(|(_, distance)| *distance <= HANDLE_RADIUS)
        .min_by(|(_, a), (_, b)| a.total_cmp(b))
        .map(|(at, _)| at)
}

fn near(value: f64, low: f64, high: f64) -> Option<Side> {
    let (to_low, to_high) = ((value - low).abs(), (value - high).abs());
    if to_low <= OUTLINE_REACH && to_low <= to_high {
        Some(Side::Low)
    } else if to_high <= OUTLINE_REACH {
        Some(Side::High)
    } else {
        None
    }
}

fn outline_handle(rect: Rect, point: Point) -> Option<Handle> {
    let x = near(point.x, rect.x0, rect.x1);
    let y = near(point.y, rect.y0, rect.y1);
    let within_x = point.x >= rect.x0 - OUTLINE_REACH && point.x <= rect.x1 + OUTLINE_REACH;
    let within_y = point.y >= rect.y0 - OUTLINE_REACH && point.y <= rect.y1 + OUTLINE_REACH;
    match (x, y) {
        (Some(_), Some(_)) => Some(Handle::Outline { x, y }),
        (Some(_), None) if within_y => Some(Handle::Outline { x, y }),
        (None, Some(_)) if within_x => Some(Handle::Outline { x, y }),
        _ => None,
    }
}

/// The handle of `element` at `point`, the nearest of the dots or the outline's zone.
pub(crate) fn handle_at(element: &Element, point: Point) -> Option<Handle> {
    match &element.kind {
        Kind::Segment { .. } => nearest(&dots(element), point).map(Handle::Endpoint),
        Kind::Triangle(_) => nearest(&dots(element), point).map(Handle::Vertex),
        Kind::Rectangle { .. } | Kind::Ellipse { .. } | Kind::Text(_) => {
            outline_handle(outline(element), point)
        }
        Kind::Freehand(_) => None,
    }
}

/// The corners of the box an element is drawn in, `None` for a kind that has none.
fn box_of(kind: &Kind) -> Option<(Point, Point)> {
    match kind {
        Kind::Rectangle { min, max } => {
            let rect = Rect::from_points(*min, *max);
            Some((Point::new(rect.x0, rect.y0), Point::new(rect.x1, rect.y1)))
        }
        Kind::Ellipse { center, radii } => {
            let reach = Vec2::new(radii.x.abs(), radii.y.abs());
            Some((*center - reach, *center + reach))
        }
        _ => None,
    }
}

fn kind_in_box(like: &Kind, min: Point, max: Point) -> Kind {
    match like {
        Kind::Ellipse { .. } => Kind::Ellipse {
            center: min.midpoint(max),
            radii: (max - min) / 2.0,
        },
        _ => Kind::Rectangle { min, max },
    }
}

/// One axis of a box with its `side` moved by `delta`: from the centre with `alt`, and past the
/// opposite side it flips.
fn edge_range(low: f64, high: f64, side: Side, delta: f64, alt: bool) -> (f64, f64) {
    let moved = side.pick(low, high) + delta;
    if alt {
        let centre = f64::midpoint(low, high);
        let half = (moved - centre).abs();
        (centre - half, centre + half)
    } else {
        let fixed = side.other().pick(low, high);
        (moved.min(fixed), moved.max(fixed))
    }
}

/// An axis of the length `extent` around the middle of `low` and `high`.
fn centred_range(low: f64, high: f64, extent: f64) -> (f64, f64) {
    let centre = f64::midpoint(low, high);
    (centre - extent / 2.0, centre + extent / 2.0)
}

/// The box `(min, max)` with the handle's side or corner moved by `delta`. Shift makes a square,
/// Alt grows from the centre.
fn resized_box(
    (min, max): (Point, Point),
    x: Option<Side>,
    y: Option<Side>,
    delta: Vec2,
    shift: bool,
    alt: bool,
) -> (Point, Point) {
    match (x, y) {
        (Some(x), Some(y)) => {
            let corner = Point::new(x.pick(min.x, max.x), y.pick(min.y, max.y));
            let anchor = if alt {
                min.midpoint(max)
            } else {
                Point::new(x.other().pick(min.x, max.x), y.other().pick(min.y, max.y))
            };
            geometry::constrained_box(anchor, corner + delta, shift, alt)
        }
        (Some(x), None) => {
            let (x0, x1) = edge_range(min.x, max.x, x, delta.x, alt);
            let (y0, y1) = if shift {
                centred_range(min.y, max.y, x1 - x0)
            } else {
                (min.y, max.y)
            };
            (Point::new(x0, y0), Point::new(x1, y1))
        }
        (None, Some(y)) => {
            let (y0, y1) = edge_range(min.y, max.y, y, delta.y, alt);
            let (x0, x1) = if shift {
                centred_range(min.x, max.x, y1 - y0)
            } else {
                (min.x, max.x)
            };
            (Point::new(x0, y0), Point::new(x1, y1))
        }
        (None, None) => (min, max),
    }
}

fn nearest_of(candidates: &[Point], target: Point) -> Point {
    candidates
        .iter()
        .copied()
        .min_by(|a, b| (*a - target).hypot2().total_cmp(&(*b - target).hypot2()))
        .unwrap_or(target)
}

/// The vertex `target` of a triangle whose opposite edge runs from `p` to `q`, constrained.
///
/// - Shift: on a line across the edge through an end or its middle, so the corner is a right
///   angle or the apex of an isosceles triangle.
/// - Alt: as far from `anchor`, one end of the edge, as the edge is long. The anchor is the end
///   nearer to that at the first use and stays for the interaction.
/// - Both: the nearest corner of an equilateral triangle on the edge.
fn constrained_vertex(
    (p, q): (Point, Point),
    target: Point,
    shift: bool,
    alt: bool,
    anchor: &mut Option<usize>,
) -> Point {
    let edge = q - p;
    let length = edge.hypot();
    let Some(along) = geometry::unit(edge) else {
        return target;
    };
    let across = Vec2::new(-along.y, along.x);
    let middle = p.midpoint(q);
    match (shift, alt) {
        (false, false) => target,
        (true, false) => {
            let lines = [p, q, middle].map(|at| target - along * (target - at).dot(along));
            nearest_of(&lines, target)
        }
        (false, true) => {
            let at = *anchor.get_or_insert_with(|| {
                let off = |end: Point| ((target - end).hypot() - length).abs();
                usize::from(off(q) < off(p))
            });
            let end = if at == 0 { p } else { q };
            geometry::unit(target - end).map_or(target, |direction| end + direction * length)
        }
        (true, true) => {
            let height = length * 3.0_f64.sqrt() / 2.0;
            nearest_of(
                &[
                    middle + across * height,
                    middle - across * height,
                    p + across * length,
                    p - across * length,
                    q + across * length,
                    q - across * length,
                ],
                target,
            )
        }
    }
}

/// The factor a side of the box `(low, high)` moved by `delta` makes of the axis, and the
/// coordinate that stays: the opposite side, or the middle with `alt`. A drag past the opposite
/// side makes the factor negative, which mirrors.
fn axis_factor(low: f64, high: f64, side: Side, delta: f64, alt: bool) -> (f64, f64) {
    let grabbed = side.pick(low, high);
    let fixed = if alt {
        f64::midpoint(low, high)
    } else {
        side.other().pick(low, high)
    };
    let span = grabbed - fixed;
    if span.abs() < f64::EPSILON {
        return (1.0, fixed);
    }
    ((grabbed + delta - fixed) / span, fixed)
}

/// The text with the side or corner of its `bounds` dragged by `delta`: each axis stretches
/// about the side that stays. Shift stretches both axes by the same factor, the larger one for
/// a corner and the dragged axis' for an edge.
fn resized_text(
    text: &Text,
    bounds: Rect,
    (x, y): (Option<Side>, Option<Side>),
    delta: Vec2,
    shift: bool,
    alt: bool,
) -> Text {
    let middle = bounds.center();
    let (mut fx, ax) = x.map_or((1.0, middle.x), |side| {
        axis_factor(bounds.x0, bounds.x1, side, delta.x, alt)
    });
    let (mut fy, ay) = y.map_or((1.0, middle.y), |side| {
        axis_factor(bounds.y0, bounds.y1, side, delta.y, alt)
    });
    if shift {
        let uniform = match (x, y) {
            (Some(_), Some(_)) if fy.abs() > fx.abs() => fy,
            (None, Some(_)) => fy,
            _ => fx,
        };
        (fx, fy) = (uniform, uniform);
    }
    // a stretch never makes a text vanish or flip a scale to zero
    let limited = |scale: f64, factor: f64| {
        let wanted = scale * factor;
        let kept = wanted
            .abs()
            .clamp(MIN_STRETCH, MAX_STRETCH)
            .copysign(wanted);
        (kept, kept / scale)
    };
    let (scale_x, fx) = limited(text.scale.x, fx);
    let (scale_y, fy) = limited(text.scale.y, fy);
    text.placed(
        Point::new(
            ax + (text.origin.x - ax) * fx,
            ay + (text.origin.y - ay) * fy,
        ),
        Vec2::new(scale_x, scale_y),
    )
}

/// A handle being dragged: the element as it was, where the drag began, and what the modifiers
/// make of the pointer's place. The kind is made from the original each time, so a modifier
/// pressed or let go mid-drag applies at once.
#[derive(Debug)]
pub(crate) struct Resize {
    pub original: Arc<Element>,
    pub handle: Handle,
    start: Point,
    latched: Option<usize>,
}

impl Resize {
    pub(crate) fn new(original: Arc<Element>, handle: Handle, start: Point) -> Self {
        Self {
            original,
            handle,
            start,
            latched: None,
        }
    }

    /// The kind with the handle dragged to `current`.
    pub(crate) fn kind(&mut self, current: Point, shift: bool, alt: bool) -> Kind {
        let delta = current - self.start;
        let style = self.original.style;
        match (&self.original.kind, self.handle) {
            (Kind::Segment { from, to, arrow }, Handle::Endpoint(at)) => {
                let (moved, fixed) = if at == 0 { (*from, *to) } else { (*to, *from) };
                let end = geometry::constrained_endpoint(fixed, moved + delta, shift);
                let (from, to) = if at == 0 { (end, *to) } else { (*from, end) };
                Kind::Segment {
                    from,
                    to,
                    arrow: *arrow,
                }
            }
            (Kind::Triangle(vertices), Handle::Vertex(at)) => {
                let drawn = geometry::rendered_vertex(vertices, at, style.roundness);
                let free = geometry::dragged_vertex(vertices, at, drawn + delta, style.roundness);
                let [a, b, c] = *vertices;
                let opposite = match at {
                    0 => (b, c),
                    1 => (c, a),
                    _ => (a, b),
                };
                let at_end = constrained_vertex(opposite, free, shift, alt, &mut self.latched);
                Kind::Triangle(match at {
                    0 => [at_end, b, c],
                    1 => [a, at_end, c],
                    _ => [a, b, at_end],
                })
            }
            (Kind::Text(text), Handle::Outline { x, y }) => Kind::Text(resized_text(
                text,
                self.original.bounds,
                (x, y),
                delta,
                shift,
                alt,
            )),
            (kind, Handle::Outline { x, y }) => match box_of(kind) {
                Some(corners) => {
                    let (min, max) = resized_box(corners, x, y, delta, shift, alt);
                    kind_in_box(kind, min, max)
                }
                None => kind.clone(),
            },
            (kind, _) => kind.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::geometry::Style;

    fn style() -> Style {
        Style {
            size: 4.0,
            rgb: [0; 3],
            opacity: 1.0,
            roundness: 0.0,
            filled: false,
        }
    }

    fn close(a: Point, b: Point) -> bool {
        (a - b).hypot() < 1e-6
    }

    const EDGE: (Point, Point) = (Point::new(0.0, 0.0), Point::new(100.0, 0.0));

    #[test]
    fn shift_puts_a_triangle_vertex_on_a_line_across_the_opposite_edge() {
        let mut anchor = None;
        let snapped = constrained_vertex(EDGE, Point::new(48.0, 70.0), true, false, &mut anchor);
        assert!(
            close(snapped, Point::new(50.0, 70.0)),
            "the middle: {snapped:?}"
        );
        let snapped = constrained_vertex(EDGE, Point::new(97.0, 70.0), true, false, &mut anchor);
        assert!(
            close(snapped, Point::new(100.0, 70.0)),
            "a right angle: {snapped:?}"
        );
    }

    #[test]
    fn alt_keeps_the_side_from_the_latched_end_as_long_as_the_edge_and_the_end_stays() {
        let mut anchor = None;
        let first = constrained_vertex(EDGE, Point::new(30.0, 40.0), false, true, &mut anchor);
        assert_eq!(
            anchor,
            Some(1),
            "the end whose distance is nearer the edge's length"
        );
        assert!(((first - EDGE.1).hypot() - 100.0).abs() < 1e-6);
        let later = constrained_vertex(EDGE, Point::new(2.0, 10.0), false, true, &mut anchor);
        assert!(
            ((later - EDGE.1).hypot() - 100.0).abs() < 1e-6,
            "still from the latched end"
        );
    }

    #[test]
    fn shift_and_alt_make_the_nearest_equilateral_corner() {
        let mut anchor = None;
        let up = constrained_vertex(EDGE, Point::new(52.0, 80.0), true, true, &mut anchor);
        let height = 100.0 * 3.0_f64.sqrt() / 2.0;
        assert!(close(up, Point::new(50.0, height)), "{up:?}");
        let down = constrained_vertex(EDGE, Point::new(40.0, -90.0), true, true, &mut anchor);
        assert!(
            close(down, Point::new(50.0, -height)),
            "either side: {down:?}"
        );
        let flat = constrained_vertex(
            (Point::ORIGIN, Point::ORIGIN),
            Point::new(1.0, 2.0),
            true,
            true,
            &mut anchor,
        );
        assert_eq!(flat, Point::new(1.0, 2.0), "no edge, no constraint");
    }

    #[test]
    fn the_outline_zones_name_an_edge_or_a_corner_and_nothing_far_from_it() {
        let rect = Rect::new(0.0, 0.0, 100.0, 50.0);
        let zone = |x, y| outline_handle(rect, Point::new(x, y));
        assert_eq!(
            zone(0.0, 25.0),
            Some(Handle::Outline {
                x: Some(Side::Low),
                y: None
            })
        );
        assert_eq!(
            zone(104.0, 25.0),
            Some(Handle::Outline {
                x: Some(Side::High),
                y: None
            })
        );
        assert_eq!(
            zone(50.0, -4.0),
            Some(Handle::Outline {
                x: None,
                y: Some(Side::Low)
            })
        );
        assert_eq!(
            zone(103.0, 53.0),
            Some(Handle::Outline {
                x: Some(Side::High),
                y: Some(Side::High)
            })
        );
        assert_eq!(zone(50.0, 25.0), None, "the inside");
        assert_eq!(zone(50.0, -20.0), None);
        assert_eq!(
            zone(-3.0, 80.0),
            None,
            "on the line of the edge, past its end"
        );
    }

    #[test]
    fn an_edge_flips_past_the_opposite_side_and_alt_mirrors_it_about_the_centre() {
        let corners = (Point::new(0.0, 0.0), Point::new(100.0, 50.0));
        let right = Some(Side::High);
        let (min, max) = resized_box(corners, right, None, Vec2::new(-130.0, 0.0), false, false);
        assert_eq!((min.x, max.x), (-30.0, 0.0), "flipped");
        let (min, max) = resized_box(corners, right, None, Vec2::new(20.0, 0.0), false, true);
        assert_eq!((min.x, max.x), (-20.0, 120.0), "from the centre");
        let (min, max) = resized_box(corners, right, None, Vec2::new(-20.0, 0.0), true, false);
        assert_eq!(
            (max.x - min.x, max.y - min.y),
            (80.0, 80.0),
            "square, centred on the old centre"
        );
        assert_eq!(f64::midpoint(min.y, max.y), 25.0);
    }

    fn any_point() -> impl Strategy<Value = Point> {
        (prop::num::f64::ANY, prop::num::f64::ANY).prop_map(|(x, y)| Point::new(x, y))
    }

    fn any_kind() -> impl Strategy<Value = Kind> {
        prop_oneof![
            prop::collection::vec(any_point(), 0..8).prop_map(Kind::Freehand),
            (any_point(), any_point(), any::<bool>()).prop_map(|(from, to, arrow)| Kind::Segment {
                from,
                to,
                arrow
            }),
            (any_point(), any_point(), any_point()).prop_map(|(a, b, c)| Kind::Triangle([a, b, c])),
            (any_point(), any_point()).prop_map(|(min, max)| Kind::Rectangle { min, max }),
            (any_point(), any_point()).prop_map(|(center, r)| Kind::Ellipse {
                center,
                radii: Vec2::new(r.x, r.y)
            }),
        ]
    }

    proptest! {
        #[test]
        fn hit_tests_and_handles_never_panic_on_degenerate_elements(
            kind in any_kind(),
            point in any_point(),
            size in prop_oneof![Just(0.0), 0.0..50.0, prop::num::f64::ANY],
            filled in any::<bool>(),
        ) {
            let style = Style { size, filled, ..style() };
            if let Some(element) = Element::new(&kind, style) {
                let _hit = hit(&element, point);
                let _handle = handle_at(&element, point);
                let _dots = dots(&element);
                let _outline = outline(&element);
            }
        }

        #[test]
        fn dragging_a_handle_to_any_point_makes_a_kind_without_panicking(
            kind in any_kind(),
            start in any_point(),
            current in any_point(),
            at in 0_usize..3,
            shift in any::<bool>(),
            alt in any::<bool>(),
        ) {
            if let Some(element) = Element::new(&kind, style()) {
                let element = Arc::new(element);
                for handle in [
                    Handle::Endpoint(at % 2),
                    Handle::Vertex(at),
                    Handle::Outline { x: Some(Side::Low), y: None },
                    Handle::Outline { x: Some(Side::High), y: Some(Side::Low) },
                ] {
                    let mut resize = Resize::new(Arc::clone(&element), handle, start);
                    let _kind = resize.kind(current, shift, alt);
                }
            }
        }
    }
}
