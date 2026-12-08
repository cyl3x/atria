//! The shapes of the annotations: a kind and a style make a filled outline, whose polygon
//! contours answer the hit tests.

use std::f64::consts::{FRAC_PI_4, PI};

use crate::text::Text;
use kurbo::{
    BezPath, Cap, Join, PathEl, Point, Rect, RoundedRect, Shape as _, Stroke, StrokeOpts, Vec2,
};

/// A cubic's control distance for a quarter of a circle.
const KAPPA: f64 = 0.552_284_749_8;
/// How far a stroke is flattened from its curve, in logical pixels.
const TOLERANCE: f64 = 0.1;
/// The widest stroke an outline is made for, in logical pixels.
const MAX_SIZE: f64 = 4096.0;
/// How far from the origin a point may be, in logical pixels; beyond it the flattening of a path
/// has no precision left and takes unbounded time.
const MAX_REACH: f64 = 1.0e6;
/// The most points of a freehand stroke an outline is made from.
const MAX_POINTS: usize = 1 << 20;

/// How an annotation looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Style {
    /// The stroke width in logical pixels.
    pub size: f64,
    pub rgb: [u8; 3],
    pub opacity: f64,
    /// 0 is square corners and ends, 1 is round.
    pub roundness: f64,
    pub filled: bool,
}

/// What an annotation is.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Kind {
    Freehand(Vec<Point>),
    Segment {
        from: Point,
        to: Point,
        arrow: bool,
    },
    Triangle([Point; 3]),
    Rectangle {
        min: Point,
        max: Point,
    },
    Ellipse {
        center: Point,
        radii: Vec2,
    },
    /// Its box and hit test come from the layout, not from an outline.
    Text(Text),
}

impl Kind {
    /// The same kind moved by `by`.
    pub(crate) fn translated(&self, by: Vec2) -> Self {
        match self {
            Self::Freehand(points) => Self::Freehand(points.iter().map(|p| *p + by).collect()),
            Self::Segment { from, to, arrow } => Self::Segment {
                from: *from + by,
                to: *to + by,
                arrow: *arrow,
            },
            Self::Triangle(vertices) => Self::Triangle(vertices.map(|p| p + by)),
            Self::Rectangle { min, max } => Self::Rectangle {
                min: *min + by,
                max: *max + by,
            },
            Self::Ellipse { center, radii } => Self::Ellipse {
                center: *center + by,
                radii: *radii,
            },
            Self::Text(text) => Self::Text(text.translated(by)),
        }
    }

    /// A rectangle that holds the kind's defining points, before any stroke width.
    pub(crate) fn extent(&self) -> Rect {
        match self {
            Self::Freehand(points) => points
                .iter()
                .fold(None::<Rect>, |rect, p| {
                    Some(rect.map_or_else(|| Rect::from_points(*p, *p), |r| r.union_pt(*p)))
                })
                .unwrap_or_default(),
            Self::Segment { from, to, .. } => Rect::from_points(*from, *to),
            Self::Triangle([a, b, c]) => Rect::from_points(*a, *b).union_pt(*c),
            Self::Rectangle { min, max } => Rect::from_points(*min, *max),
            Self::Ellipse { center, radii } => {
                Rect::from_center_size(*center, (radii.x.abs() * 2.0, radii.y.abs() * 2.0))
            }
            Self::Text(text) => text.extent(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FillRule {
    NonZero,
    EvenOdd,
}

/// An outline to fill.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Outline {
    pub path: BezPath,
    pub rule: FillRule,
}

impl Outline {
    fn empty() -> Self {
        Self {
            path: BezPath::new(),
            rule: FillRule::NonZero,
        }
    }

    pub(crate) fn bounds(&self) -> Option<Rect> {
        (!self.path.elements().is_empty()).then(|| self.path.bounding_box())
    }
}

/// `value` moved so that an edge `width` away from it lands on a whole pixel.
fn aligned(value: f64, width: f64) -> f64 {
    if !value.is_finite() || !width.is_finite() || width <= 0.0 {
        return value;
    }
    let half = width / 2.0;
    (value - half + 0.5).floor() + half
}

/// The offset that puts a freehand stroke's first point on the pixel grid.
pub(crate) fn alignment_offset(first: Point, size: f64) -> Vec2 {
    Vec2::new(
        aligned(first.x, size) - first.x,
        aligned(first.y, size) - first.y,
    )
}

fn aligned_segment(from: Point, to: Point, size: f64) -> (Point, Point) {
    let delta = to - from;
    let length = delta.hypot();
    if delta.y.abs() <= length * 1e-6 {
        let y = aligned(from.y, size);
        (Point::new(from.x, y), Point::new(to.x, y))
    } else if delta.x.abs() <= length * 1e-6 {
        let x = aligned(from.x, size);
        (Point::new(x, from.y), Point::new(x, to.y))
    } else {
        (from, to)
    }
}

fn aligned_corners(min: Point, max: Point, size: f64) -> (Point, Point) {
    (
        Point::new(aligned(min.x, size), aligned(min.y, size)),
        Point::new(aligned(max.x, size), aligned(max.y, size)),
    )
}

fn within_reach(kind: &Kind) -> bool {
    let sane = |p: &Point| p.x.abs() <= MAX_REACH && p.y.abs() <= MAX_REACH;
    match kind {
        Kind::Freehand(points) => points.len() <= MAX_POINTS && points.iter().all(sane),
        Kind::Segment { from, to, .. } => sane(from) && sane(to),
        Kind::Triangle(vertices) => vertices.iter().all(sane),
        Kind::Rectangle { min, max } => sane(min) && sane(max),
        Kind::Ellipse { center, radii } => {
            sane(center) && radii.x.abs() <= MAX_REACH && radii.y.abs() <= MAX_REACH
        }
        Kind::Text(text) => sane(&text.origin),
    }
}

/// The outline of `kind` drawn in `style`; empty for a size that draws nothing.
pub(crate) fn outline(kind: &Kind, style: &Style) -> Outline {
    let sized = style.size.is_finite() && style.size > f64::EPSILON && style.size <= MAX_SIZE;
    if !sized || !within_reach(kind) {
        return Outline::empty();
    }
    let roundness = style.roundness.clamp(0.0, 1.0);
    match kind {
        Kind::Freehand(points) => crate::freehand::outline(points, style.size, roundness, true),
        Kind::Segment {
            from,
            to,
            arrow: false,
        } => {
            let (from, to) = aligned_segment(*from, *to, style.size);
            Outline {
                path: capsule(from, to, style.size, roundness),
                rule: FillRule::NonZero,
            }
        }
        Kind::Segment {
            from,
            to,
            arrow: true,
        } => {
            let (from, to) = aligned_segment(*from, *to, style.size);
            Outline {
                path: arrow(from, to, style.size, roundness),
                rule: FillRule::NonZero,
            }
        }
        Kind::Triangle(vertices) => triangle(vertices, style, roundness),
        Kind::Rectangle { min, max } => {
            let (min, max) = aligned_corners(*min, *max, style.size);
            rectangle(min, max, style, roundness)
        }
        Kind::Ellipse { center, radii } => ellipse(*center, *radii, style),
        Kind::Text(_) => Outline::empty(),
    }
}

pub(crate) fn unit(vector: Vec2) -> Option<Vec2> {
    let length = vector.hypot();
    (length.is_finite() && length > 1e-9).then(|| vector / length)
}

/// A line with ends that go from square (0) to round (1).
fn capsule(from: Point, to: Point, size: f64, roundness: f64) -> BezPath {
    let mut path = BezPath::new();
    let length = (to - from).hypot();
    let radius = size / 2.0;
    let Some(direction) = unit(to - from) else {
        return path;
    };
    let normal = Vec2::new(-direction.y, direction.x);
    let cap = (radius * roundness).min(length / 2.0);
    let at = |u: f64, v: f64| from + direction * u + normal * v;
    let k = KAPPA;
    path.move_to(at(cap, -radius));
    path.line_to(at(length - cap, -radius));
    path.curve_to(
        at(length - cap + k * cap, -radius),
        at(length, -k * radius),
        at(length, 0.0),
    );
    path.curve_to(
        at(length, k * radius),
        at(length - cap + k * cap, radius),
        at(length - cap, radius),
    );
    path.line_to(at(cap, radius));
    path.curve_to(at(cap - k * cap, radius), at(0.0, k * radius), at(0.0, 0.0));
    path.curve_to(
        at(0.0, -k * radius),
        at(cap - k * cap, -radius),
        at(cap, -radius),
    );
    path.close_path();
    path
}

/// The points where a corner's rounding begins and ends.
fn corner(vertices: &[Point], at: usize, roundness: f64) -> (Point, Point) {
    let count = vertices.len();
    let here = vertices.get(at).copied().unwrap_or_default();
    let before = vertices
        .get((at + count - 1) % count.max(1))
        .copied()
        .unwrap_or(here);
    let after = vertices
        .get((at + 1) % count.max(1))
        .copied()
        .unwrap_or(here);
    let cut = 0.3 * roundness * (before - here).hypot().min((after - here).hypot());
    let towards =
        |other: Point| unit(other - here).map_or(here, |direction| here + direction * cut);
    (towards(before), towards(after))
}

/// A closed polygon whose corners are cut by a quadratic through the vertex.
fn rounded_polygon(vertices: &[Point], roundness: f64) -> BezPath {
    let mut path = BezPath::new();
    for (at, vertex) in vertices.iter().enumerate() {
        let (before, after) = corner(vertices, at, roundness);
        if at == 0 {
            path.move_to(before);
        } else {
            path.line_to(before);
        }
        path.quad_to(*vertex, after);
    }
    if !vertices.is_empty() {
        path.close_path();
    }
    path
}

/// Where a triangle's corner `at` is drawn: the cut corner's curve passes through the middle of
/// its control points, so a rounded corner lies inside its vertex.
pub(crate) fn rendered_vertex(vertices: &[Point; 3], at: usize, roundness: f64) -> Point {
    let here = vertices.get(at).copied().unwrap_or_default();
    let (before, after) = corner(vertices, at, roundness.clamp(0.0, 1.0));
    Point::new(
        0.5 * here.x + 0.25 * (before.x + after.x),
        0.5 * here.y + 0.25 * (before.y + after.y),
    )
}

/// The vertex that makes corner `at` drawn at `target`: the rounding moves the drawn corner
/// away from the vertex, by an amount that depends on the vertex itself.
pub(crate) fn dragged_vertex(
    vertices: &[Point; 3],
    at: usize,
    target: Point,
    roundness: f64,
) -> Point {
    let mut moved = *vertices;
    let mut vertex = target;
    for _ in 0..16 {
        if let Some(slot) = moved.get_mut(at) {
            *slot = vertex;
        }
        let drawn = rendered_vertex(&moved, at, roundness);
        let next = vertex + (target - drawn);
        if !(next.x.is_finite() && next.y.is_finite()) {
            return target;
        }
        if (next - vertex).hypot() < 1e-6 {
            return next;
        }
        vertex = next;
    }
    vertex
}

fn arrow(from: Point, to: Point, size: f64, roundness: f64) -> BezPath {
    let length = (to - from).hypot();
    let Some(direction) = unit(to - from) else {
        return BezPath::new();
    };
    let normal = Vec2::new(-direction.y, direction.x);
    let head = (size * 5.0).max(16.0).min(length);
    let base = to - direction * head;
    let wing = head * 0.45;
    let half = size / 2.0;
    let shaft = length - head;
    let vertices: Vec<Point> = if shaft <= 1e-6 {
        vec![to, base + normal * wing, base - normal * wing]
    } else {
        vec![
            from + normal * half,
            base + normal * half,
            base + normal * wing,
            to,
            base - normal * wing,
            base - normal * half,
            from - normal * half,
        ]
    };
    rounded_polygon(&vertices, roundness)
}

fn signed_area(vertices: &[Point; 3]) -> f64 {
    let [a, b, c] = *vertices;
    ((b - a).cross(c - a)) / 2.0
}

fn triangle(vertices: &[Point; 3], style: &Style, roundness: f64) -> Outline {
    let mut vertices = *vertices;
    let area = signed_area(&vertices);
    if !area.is_finite() {
        return Outline::empty();
    }
    if area < 0.0 {
        vertices.swap(1, 2);
    }
    let mut path = rounded_polygon(&vertices, roundness);
    if let (false, Some(inner)) = (style.filled, inset(&vertices, style.size)) {
        path.extend(rounded_polygon(&inner, roundness));
    }
    Outline {
        path,
        rule: FillRule::EvenOdd,
    }
}

/// The triangle moved in by `width` on every side, `None` when nothing is left.
fn inset(vertices: &[Point; 3], width: f64) -> Option<[Point; 3]> {
    let [a, b, c] = *vertices;
    let (la, lb, lc) = ((b - c).hypot(), (c - a).hypot(), (a - b).hypot());
    let perimeter = la + lb + lc;
    let area = signed_area(vertices).abs();
    if perimeter <= f64::EPSILON || area <= f64::EPSILON {
        return None;
    }
    let inradius = 2.0 * area / perimeter;
    if inradius <= width {
        return None;
    }
    let centre = Point::new(
        (la * a.x + lb * b.x + lc * c.x) / perimeter,
        (la * a.y + lb * b.y + lc * c.y) / perimeter,
    );
    let factor = 1.0 - width / inradius;
    let shrink = |vertex: Point| centre + (vertex - centre) * factor;
    Some([shrink(a), shrink(b), shrink(c)])
}

fn rectangle(min: Point, max: Point, style: &Style, roundness: f64) -> Outline {
    let half = style.size / 2.0;
    let widest = (max.x - min.x).abs().min((max.y - min.y).abs()) / 2.0 + half;
    let outer = (100.0 * roundness).min(widest);
    let inner = (outer - style.size).max(0.0);
    let contours = [
        (
            min.x - half,
            min.y - half,
            max.x + half,
            max.y + half,
            outer,
        ),
        (
            min.x + half,
            min.y + half,
            max.x - half,
            max.y - half,
            inner,
        ),
    ];
    let mut path = BezPath::new();
    for (x0, y0, x1, y1, radius) in contours.into_iter().take(if style.filled { 1 } else { 2 }) {
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        path.extend(RoundedRect::new(x0, y0, x1, y1, radius).path_elements(TOLERANCE));
    }
    Outline {
        path,
        rule: FillRule::EvenOdd,
    }
}

fn ellipse(center: Point, radii: Vec2, style: &Style) -> Outline {
    let half = style.size / 2.0;
    if style.filled {
        let path = kurbo::Ellipse::new(
            center,
            Vec2::new((radii.x + half).max(0.0), (radii.y + half).max(0.0)),
            0.0,
        )
        .to_path(TOLERANCE);
        return Outline {
            path,
            rule: FillRule::NonZero,
        };
    }
    let curve = kurbo::Ellipse::new(center, radii, 0.0).to_path(TOLERANCE);
    let stroke = Stroke::new(style.size)
        .with_join(Join::Miter)
        .with_caps(Cap::Butt)
        .with_miter_limit(4.0);
    Outline {
        path: kurbo::stroke(curve, &stroke, &StrokeOpts::default(), TOLERANCE),
        rule: FillRule::NonZero,
    }
}

/// The flattened contours of an outline: closed polygons.
pub(crate) fn contours(outline: &Outline) -> Vec<Vec<Point>> {
    let mut all: Vec<Vec<Point>> = Vec::new();
    let mut current: Vec<Point> = Vec::new();
    kurbo::flatten(
        outline.path.elements().iter().copied(),
        TOLERANCE,
        |element| match element {
            PathEl::MoveTo(point) => {
                if current.len() > 1 {
                    all.push(std::mem::take(&mut current));
                }
                current.clear();
                current.push(point);
            }
            PathEl::LineTo(point) => current.push(point),
            PathEl::ClosePath => {
                if current.len() > 1 {
                    all.push(std::mem::take(&mut current));
                }
                current.clear();
            }
            PathEl::QuadTo(..) | PathEl::CurveTo(..) => {}
        },
    );
    if current.len() > 1 {
        all.push(current);
    }
    all
}

fn edges(contours: &[Vec<Point>]) -> impl Iterator<Item = (Point, Point)> + '_ {
    contours.iter().flat_map(|contour| {
        contour
            .iter()
            .zip(contour.iter().cycle().skip(1))
            .map(|(a, b)| (*a, *b))
    })
}

/// Whether `point` is inside the filled area.
pub(crate) fn inside(contours: &[Vec<Point>], rule: FillRule, point: Point) -> bool {
    let mut winding = 0_i32;
    let mut crossings = 0_u32;
    for (a, b) in edges(contours) {
        if (a.y <= point.y) != (b.y <= point.y) {
            let along = (point.y - a.y) / (b.y - a.y);
            if a.x + along * (b.x - a.x) > point.x {
                crossings += 1;
                winding += if b.y > a.y { 1 } else { -1 };
            }
        }
    }
    match rule {
        FillRule::NonZero => winding != 0,
        FillRule::EvenOdd => crossings % 2 == 1,
    }
}

/// Whether the filled area reaches into `rect`: it holds the centre, or an edge passes through.
pub(crate) fn reaches(contours: &[Vec<Point>], rule: FillRule, rect: Rect) -> bool {
    inside(contours, rule, rect.center()) || edges(contours).any(|(a, b)| meets(a, b, rect))
}

/// Whether the segment from `a` to `b` meets `rect`: their boxes overlap, and the corners don't
/// all lie on one side of the segment's line.
fn meets(a: Point, b: Point, rect: Rect) -> bool {
    if a.x.max(b.x) < rect.x0
        || a.x.min(b.x) > rect.x1
        || a.y.max(b.y) < rect.y0
        || a.y.min(b.y) > rect.y1
    {
        return false;
    }
    let sides = [
        (rect.x0, rect.y0),
        (rect.x1, rect.y0),
        (rect.x1, rect.y1),
        (rect.x0, rect.y1),
    ]
    .map(|(x, y)| orientation(a, b, Point::new(x, y)));
    !(sides.iter().all(|side| *side > 0.0) || sides.iter().all(|side| *side < 0.0))
}

fn segment_distance(a: Point, b: Point, point: Point) -> f64 {
    let along = b - a;
    let square = along.hypot2();
    let t = if square <= f64::EPSILON {
        0.0
    } else {
        ((point - a).dot(along) / square).clamp(0.0, 1.0)
    };
    (a + along * t - point).hypot()
}

fn orientation(a: Point, b: Point, c: Point) -> f64 {
    (b - a).cross(c - a)
}

fn segments_cross(a: Point, b: Point, c: Point, d: Point) -> bool {
    let (o1, o2) = (orientation(a, b, c), orientation(a, b, d));
    let (o3, o4) = (orientation(c, d, a), orientation(c, d, b));
    (o1 > 0.0) != (o2 > 0.0) && (o3 > 0.0) != (o4 > 0.0)
}

fn segments_distance(a: Point, b: Point, c: Point, d: Point) -> f64 {
    if segments_cross(a, b, c, d) {
        return 0.0;
    }
    segment_distance(a, b, c)
        .min(segment_distance(a, b, d))
        .min(segment_distance(c, d, a))
        .min(segment_distance(c, d, b))
}

/// Whether the capsule from `a` to `b` with `radius` touches the filled area: the real outline,
/// so the hollow inside of an outline is not touched.
pub(crate) fn swept(
    contours: &[Vec<Point>],
    rule: FillRule,
    a: Point,
    b: Point,
    radius: f64,
) -> bool {
    inside(contours, rule, a)
        || inside(contours, rule, b)
        || edges(contours).any(|(c, d)| segments_distance(a, b, c, d) <= radius)
}

/// The angle of `vector` snapped to a multiple of `step`, its length kept.
pub(crate) fn snapped(vector: Vec2, step: f64) -> Vec2 {
    let length = vector.hypot();
    if length <= f64::EPSILON {
        return vector;
    }
    let angle = (vector.atan2() / step).round() * step;
    rotated(Vec2::new(length, 0.0), angle)
}

/// `to` with its direction from `from` snapped to a multiple of 45 degrees when `snap` holds.
pub(crate) fn constrained_endpoint(from: Point, to: Point, snap: bool) -> Point {
    if snap {
        from + snapped(to - from, FRAC_PI_4)
    } else {
        to
    }
}

/// The corners of the box a drag from `start` to `current` draws: Shift makes it square, Alt
/// grows it from the centre.
pub(crate) fn constrained_box(
    start: Point,
    current: Point,
    shift: bool,
    alt: bool,
) -> (Point, Point) {
    let mut delta = current - start;
    if shift {
        let side = delta.x.abs().max(delta.y.abs());
        delta = Vec2::new(
            side.copysign(if delta.x.is_sign_negative() {
                -1.0
            } else {
                1.0
            }),
            side.copysign(if delta.y.is_sign_negative() {
                -1.0
            } else {
                1.0
            }),
        );
    }
    if alt {
        let reach = Vec2::new(delta.x.abs(), delta.y.abs());
        (start - reach, start + reach)
    } else {
        let end = start + delta;
        (
            Point::new(start.x.min(end.x), start.y.min(end.y)),
            Point::new(start.x.max(end.x), start.y.max(end.y)),
        )
    }
}

/// The equilateral triangle a drag draws: the apex at `start` and the base across the drag
/// (Shift snaps its axis), or, with Alt, `start` as the centre and the dragged point a vertex.
pub(crate) fn drawn_triangle(start: Point, current: Point, shift: bool, alt: bool) -> [Point; 3] {
    let end = constrained_endpoint(start, current, shift);
    if alt {
        let radius = end - start;
        let turn = |angle: f64| start + rotated(radius, angle);
        return [end, turn(2.0 * PI / 3.0), turn(-2.0 * PI / 3.0)];
    }
    let axis = end - start;
    let half = axis.hypot() / 3.0_f64.sqrt();
    let normal = unit(Vec2::new(-axis.y, axis.x)).unwrap_or(Vec2::ZERO) * half;
    [start, end + normal, end - normal]
}

fn rotated(vector: Vec2, angle: f64) -> Vec2 {
    let (sin, cos) = angle.sin_cos();
    Vec2::new(
        vector.x * cos - vector.y * sin,
        vector.x * sin + vector.y * cos,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn style(size: f64, roundness: f64, filled: bool) -> Style {
        Style {
            size,
            rgb: [255, 0, 0],
            opacity: 1.0,
            roundness,
            filled,
        }
    }

    fn drawn(kind: &Kind, style: &Style) -> (Outline, Vec<Vec<Point>>) {
        let outline = outline(kind, style);
        let contours = contours(&outline);
        (outline, contours)
    }

    #[test]
    fn a_square_ended_line_reaches_its_endpoints_and_a_round_one_does_not_reach_its_corners() {
        let kind = Kind::Segment {
            from: Point::new(0.0, 0.0),
            to: Point::new(100.0, 0.0),
            arrow: false,
        };
        let (square, square_contours) = drawn(&kind, &style(10.0, 0.0, false));
        let (_, round_contours) = drawn(&kind, &style(10.0, 1.0, false));
        let bounds = square.bounds().expect("bounds");
        assert!((bounds.x0 - 0.0).abs() < 1e-6 && (bounds.x1 - 100.0).abs() < 1e-6);
        assert!((bounds.y0 + 5.0).abs() < 1e-6 && (bounds.y1 - 5.0).abs() < 1e-6);
        let corner = Point::new(0.5, 4.5);
        assert!(inside(&square_contours, FillRule::NonZero, corner));
        assert!(!inside(&round_contours, FillRule::NonZero, corner));
    }

    #[test]
    fn a_horizontal_line_is_aligned_to_pixels_and_a_slanted_one_is_not() {
        let line = |to_y| Kind::Segment {
            from: Point::new(0.0, 10.3),
            to: Point::new(50.0, to_y),
            arrow: false,
        };
        let flat = outline(&line(10.3), &style(4.0, 0.0, false))
            .bounds()
            .expect("flat");
        assert!(
            (flat.y0 - flat.y0.round()).abs() < 1e-9,
            "the edge is on a pixel: {}",
            flat.y0
        );
        let slanted = outline(&line(20.0), &style(4.0, 0.0, false))
            .bounds()
            .expect("slanted");
        assert!(slanted.y0 < 10.3);
    }

    #[test]
    fn an_arrow_has_a_head_wider_than_its_shaft_and_a_short_one_is_only_a_head() {
        let arrow = |to_x| Kind::Segment {
            from: Point::new(0.0, 0.0),
            to: Point::new(to_x, 0.0),
            arrow: true,
        };
        let (long, contours) = drawn(&arrow(100.0), &style(4.0, 0.0, false));
        let bounds = long.bounds().expect("bounds");
        assert!(bounds.height() > 15.0, "the head spans {}", bounds.height());
        assert!(
            inside(&contours, FillRule::NonZero, Point::new(10.0, 0.0)),
            "the shaft"
        );
        assert!(
            !inside(&contours, FillRule::NonZero, Point::new(10.0, 6.0)),
            "beside the shaft"
        );
        let (short, _) = drawn(&arrow(8.0), &style(4.0, 0.0, false));
        assert!(short.bounds().is_some_and(|b| b.x1 <= 8.0 + 1e-6));
    }

    #[test]
    fn a_hollow_rectangle_is_hit_on_its_outline_only_and_a_filled_one_everywhere() {
        let kind = Kind::Rectangle {
            min: Point::new(10.0, 10.0),
            max: Point::new(110.0, 70.0),
        };
        let centre = Point::new(60.0, 40.0);
        let (hollow, hollow_contours) = drawn(&kind, &style(4.0, 0.0, false));
        let (_, solid_contours) = drawn(&kind, &style(4.0, 0.0, true));
        assert!(!swept(&hollow_contours, hollow.rule, centre, centre, 5.0));
        assert!(swept(
            &hollow_contours,
            hollow.rule,
            centre,
            Point::new(60.0, 10.0),
            5.0
        ));
        assert!(swept(&solid_contours, hollow.rule, centre, centre, 1.0));
    }

    #[test]
    fn an_ellipse_outline_is_hollow_and_filled_covers_the_stroke_extent() {
        let kind = Kind::Ellipse {
            center: Point::new(50.0, 50.0),
            radii: Vec2::new(40.0, 20.0),
        };
        let (hollow, hollow_contours) = drawn(&kind, &style(4.0, 0.0, false));
        let (filled, filled_contours) = drawn(&kind, &style(4.0, 0.0, true));
        assert!(!inside(
            &hollow_contours,
            hollow.rule,
            Point::new(50.0, 50.0)
        ));
        assert!(inside(
            &hollow_contours,
            hollow.rule,
            Point::new(90.0, 50.0)
        ));
        assert!(inside(
            &filled_contours,
            filled.rule,
            Point::new(50.0, 50.0)
        ));
        assert!(inside(
            &filled_contours,
            filled.rule,
            Point::new(91.5, 50.0)
        ));
    }

    #[test]
    fn a_triangle_outline_leaves_the_middle_open_and_a_thick_one_is_solid() {
        let vertices = [
            Point::new(0.0, 0.0),
            Point::new(100.0, 0.0),
            Point::new(50.0, 87.0),
        ];
        let (thin, contours) = drawn(&Kind::Triangle(vertices), &style(4.0, 0.0, false));
        assert!(!inside(&contours, thin.rule, Point::new(50.0, 30.0)));
        assert!(inside(&contours, thin.rule, Point::new(50.0, 1.0)));
        let (thick, contours) = drawn(&Kind::Triangle(vertices), &style(60.0, 0.0, false));
        assert!(
            inside(&contours, thick.rule, Point::new(50.0, 30.0)),
            "no room for an inside"
        );
    }

    #[test]
    fn degenerate_shapes_make_no_panic_and_a_zero_size_draws_nothing() {
        let point = Point::new(5.0, 5.0);
        for kind in [
            Kind::Segment {
                from: point,
                to: point,
                arrow: false,
            },
            Kind::Segment {
                from: point,
                to: point,
                arrow: true,
            },
            Kind::Triangle([point; 3]),
            Kind::Rectangle {
                min: point,
                max: point,
            },
            Kind::Ellipse {
                center: point,
                radii: Vec2::ZERO,
            },
        ] {
            drop(outline(&kind, &style(4.0, 0.5, false)));
            assert!(outline(&kind, &style(0.0, 0.5, false)).bounds().is_none());
        }
    }

    #[test]
    fn shift_snaps_to_45_degrees_squares_boxes_and_alt_grows_from_the_centre() {
        let start = Point::new(10.0, 10.0);
        let snapped = constrained_endpoint(start, Point::new(60.0, 22.0), true);
        assert!((snapped.y - 10.0).abs() < 1e-6, "{snapped:?}");
        let slanted = constrained_endpoint(start, Point::new(50.0, 40.0), true);
        assert!(((slanted.x - 10.0) - (slanted.y - 10.0)).abs() < 1e-6);
        let (min, max) = constrained_box(start, Point::new(60.0, 30.0), true, false);
        assert_eq!((max.x - min.x, max.y - min.y), (50.0, 50.0));
        let (min, max) = constrained_box(start, Point::new(-10.0, -30.0), true, false);
        assert_eq!(
            (min, max),
            (Point::new(-30.0, -30.0), start),
            "each axis keeps its sign"
        );
        let (min, max) = constrained_box(start, Point::new(30.0, 20.0), false, true);
        assert_eq!((min, max), (Point::new(-10.0, 0.0), Point::new(30.0, 20.0)));
    }

    #[test]
    fn a_dragged_triangle_is_equilateral_from_the_apex_or_around_the_centre() {
        let side = |a: Point, b: Point| (a - b).hypot();
        let start = Point::new(0.0, 0.0);
        let [a, b, c] = drawn_triangle(start, Point::new(40.0, 10.0), false, false);
        assert_eq!(a, start);
        assert!((side(a, b) - side(b, c)).abs() < 1e-6 && (side(a, c) - side(b, c)).abs() < 1e-6);
        let [a, b, c] = drawn_triangle(start, Point::new(30.0, 0.0), false, true);
        assert!((side(a, b) - side(b, c)).abs() < 1e-6);
        let centre = Point::new((a.x + b.x + c.x) / 3.0, (a.y + b.y + c.y) / 3.0);
        assert!((centre - start).hypot() < 1e-6, "the start is the centre");
    }

    #[test]
    fn a_size_or_a_reach_beyond_the_limits_makes_no_outline() {
        let near = Point::new(1.0, 1.0);
        let far = Point::new(1.0e9, 1.0e9);
        let by = |size| Style {
            size,
            rgb: [0; 3],
            opacity: 1.0,
            roundness: 1.0,
            filled: false,
        };
        assert!(
            outline(
                &Kind::Freehand(vec![near, near + Vec2::new(9.0, 9.0)]),
                &by(1.0e12)
            )
            .bounds()
            .is_none()
        );
        assert!(
            outline(&Kind::Freehand(vec![near, far]), &by(4.0))
                .bounds()
                .is_none()
        );
        assert!(
            outline(
                &Kind::Ellipse {
                    center: near,
                    radii: Vec2::new(1.0e12, 1.0)
                },
                &by(4.0)
            )
            .bounds()
            .is_none()
        );
        assert!(
            outline(
                &Kind::Rectangle {
                    min: Point::new(f64::NAN, 0.0),
                    max: near
                },
                &by(4.0)
            )
            .bounds()
            .is_none()
        );
    }
}
