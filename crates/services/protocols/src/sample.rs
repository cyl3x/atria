//! A live sample of an output: the box asked of the compositor for a square of pixels around a
//! point, the square made from the frame that comes back, and when the next frame is asked for.
//! Plain functions and a state machine over numbers and bytes, tested without a compositor; the
//! Wayland side is in `client/sample.rs`.
//!
//! The box follows `wlr-screencopy` as wlroots 0.20 implements it: the logical box is turned by
//! the inverse of the output's transform, then each field is multiplied by the output's scale
//! (a `float`) and truncated. Nothing clamps it, and a box outside the buffer fails the frame.

use atria_core::Pixels;
use atria_core::definition::Color;

use crate::frames;
use crate::state::Transform;

/// The most pixels a side of a sample has: a larger picture is a preview's.
const LARGEST: i32 = 64;

/// How often the box is grown, by twice the pixels each time, before the frame is taken as it
/// is. The compositor truncates from the box's far edge in a turned output, so a pixel at the
/// output's edge may need the box to reach a distance in.
const GROWTHS: u32 = 7;

/// What a sample is of: a square of `size` pixels of the output `output`, whose pixel (`x`, `y`)
/// is at its centre, in the output's pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Point {
    pub(crate) output: String,
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) size: u32,
}

impl Point {
    /// A point with `size` cut to 1 through 64.
    pub(crate) fn new(output: String, x: i32, y: i32, size: i32) -> Self {
        Self {
            output,
            x,
            y,
            size: size.clamp(1, LARGEST).unsigned_abs(),
        }
    }
}

/// How an output shows its pixels, as far as a sample needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Geometry {
    /// The size in physical pixels, as shown: the buffer turned upright.
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Physical pixels per logical pixel, as the compositor holds it (an `f32`).
    pub(crate) scale: f32,
    pub(crate) transform: Transform,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rect {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

impl Rect {
    fn right(self) -> i64 {
        self.x + self.width
    }

    fn bottom(self) -> i64 {
        self.y + self.height
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let (width, height) = (
            self.right().min(other.right()) - x,
            self.bottom().min(other.bottom()) - y,
        );
        (width > 0 && height > 0).then_some(Self {
            x,
            y,
            width,
            height,
        })
    }

    fn contains(self, other: Self) -> bool {
        self.x <= other.x
            && self.y <= other.y
            && self.right() >= other.right()
            && self.bottom() >= other.bottom()
    }

    fn grown(self, by: i64) -> Self {
        Self {
            x: self.x - by,
            y: self.y - by,
            width: self.width + 2 * by,
            height: self.height + 2 * by,
        }
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "pixel counts are far below 2^24"
)]
fn float(value: i64) -> f32 {
    value as f32
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a pixel count; the cast truncates toward zero, as the compositor's does"
)]
fn truncated(value: f32) -> i64 {
    value as i64
}

/// `wlr_box_transform`: `src` turned by `transform` inside a `width` by `height` space.
fn box_transform(src: Rect, transform: Transform, width: i64, height: i64) -> Rect {
    let (box_width, box_height) = if transform.swaps_axes() {
        (src.height, src.width)
    } else {
        (src.width, src.height)
    };
    let (x, y) = match transform {
        Transform::Normal => (src.x, src.y),
        Transform::Rotated90 => (height - src.y - src.height, src.x),
        Transform::Rotated180 => (width - src.x - src.width, height - src.y - src.height),
        Transform::Rotated270 => (src.y, width - src.x - src.width),
        Transform::Flipped => (width - src.x - src.width, src.y),
        Transform::Flipped90 => (src.y, src.x),
        Transform::Flipped180 => (src.x, height - src.y - src.height),
        Transform::Flipped270 => (height - src.y - src.height, width - src.x - src.width),
    };
    Rect {
        x,
        y,
        width: box_width,
        height: box_height,
    }
}

fn inverse(transform: Transform) -> Transform {
    match transform {
        Transform::Rotated90 => Transform::Rotated270,
        Transform::Rotated270 => Transform::Rotated90,
        other => other,
    }
}

/// The scale a compositor holds for the `announced` one of its output management, which is a
/// fixed-point number in 1/256 steps (1.2 arrives as 1.19921875). Sway rounds a scale to 120ths
/// (`config/output.c`, `round(scale * 120) / 120`, for the fractional-scale protocol) and wlroots
/// multiplies with the `float`.
pub(crate) fn wlroots_scale(announced: f64) -> f32 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the compositor holds an f32"
    )]
    let scale = ((announced * 120.0).round() / 120.0) as f32;
    scale
}

/// The box to ask for and what the frame it brings covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    /// The box in the output's logical pixels: x, y, width, height.
    pub(crate) region: [i32; 4],
    /// The size of the frame the compositor makes of it.
    pub(crate) buffer: (u32, u32),
    /// The part of the output the frame covers, in upright physical pixels.
    covers: Rect,
    /// Where the frame starts in the buffer, and the size of the buffer.
    origin: (i64, i64),
    space: (i64, i64),
    /// The square wanted, in upright physical pixels.
    square: Rect,
}

/// The output's size in logical pixels, as the compositor truncates it: the largest box it can
/// be asked for.
fn logical_size(geometry: Geometry) -> Rect {
    Rect {
        x: 0,
        y: 0,
        width: truncated(float(i64::from(geometry.width)) / geometry.scale),
        height: truncated(float(i64::from(geometry.height)) / geometry.scale),
    }
}

/// The frame the compositor makes of the logical `region` of an output (its box in the buffer),
/// and the part of the output in upright physical pixels that frame covers.
fn covering(geometry: Geometry, region: Rect) -> (Rect, Rect) {
    let logical = logical_size(geometry);
    let (upright_width, upright_height) = (i64::from(geometry.width), i64::from(geometry.height));
    let (buffer_width, buffer_height) = if geometry.transform.swaps_axes() {
        (upright_height, upright_width)
    } else {
        (upright_width, upright_height)
    };
    let turned = box_transform(
        region,
        inverse(geometry.transform),
        logical.width,
        logical.height,
    );
    let scale = geometry.scale;
    let buffer = Rect {
        x: truncated(float(turned.x) * scale),
        y: truncated(float(turned.y) * scale),
        width: truncated(float(turned.width) * scale),
        height: truncated(float(turned.height) * scale),
    };
    let covers = box_transform(buffer, geometry.transform, buffer_width, buffer_height);
    (buffer, covers)
}

/// The box that covers the square of `point` on an output as `geometry` says, cut to the output;
/// `None` when no pixel of the square is where a box reaches, or the output is unusable.
///
/// A box reaches the output's logical size, which at a fractional scale is a little short of its
/// last pixels: those are transparent in the square.
pub(crate) fn plan(geometry: Geometry, point: &Point) -> Option<Plan> {
    let scale = geometry.scale;
    if !scale.is_finite() || scale <= 0.0 || geometry.width == 0 || geometry.height == 0 {
        return None;
    }
    let logical = logical_size(geometry);
    let size = i64::from(point.size);
    let square = Rect {
        x: i64::from(point.x) - size / 2,
        y: i64::from(point.y) - size / 2,
        width: size,
        height: size,
    };
    let need = square.intersect(covering(geometry, logical).1)?;
    // where the pixels would be in an output that isn't turned; a turned one is made right by the
    // growth below
    let edge = |physical: i64, round: fn(f32) -> f32, limit: i64| {
        truncated(round(float(physical) / scale)).clamp(0, limit)
    };
    let left = edge(need.x, f32::floor, logical.width - 1);
    let top = edge(need.y, f32::floor, logical.height - 1);
    let mut region = Rect {
        x: left,
        y: top,
        width: edge(need.right(), f32::ceil, logical.width).max(left + 1) - left,
        height: edge(need.bottom(), f32::ceil, logical.height).max(top + 1) - top,
    }
    .intersect(logical)?;
    let mut frame = covering(geometry, region);
    for growth in 0..GROWTHS {
        if frame.1.contains(need) || region == logical {
            break;
        }
        region = region.grown(1 << growth).intersect(logical)?;
        frame = covering(geometry, region);
    }
    let (buffer, covers) = frame;
    Some(Plan {
        region: [
            i32::try_from(region.x).ok()?,
            i32::try_from(region.y).ok()?,
            i32::try_from(region.width).ok()?,
            i32::try_from(region.height).ok()?,
        ],
        buffer: (
            u32::try_from(buffer.width).ok()?,
            u32::try_from(buffer.height).ok()?,
        ),
        covers,
        origin: (buffer.x, buffer.y),
        space: if geometry.transform.swaps_axes() {
            (i64::from(geometry.height), i64::from(geometry.width))
        } else {
            (i64::from(geometry.width), i64::from(geometry.height))
        },
        square,
    })
}

fn at(value: i64) -> Option<usize> {
    usize::try_from(value).ok()
}

/// The square of `plan`, made from the frame the compositor sent (`rgba` premultiplied, `width`
/// by `height`): turned upright, and padded with transparent pixels where the output ends.
/// `None` for a frame that isn't the size announced.
pub(crate) fn compose(
    plan: &Plan,
    transform: Transform,
    y_inverted: bool,
    rgba: Vec<u8>,
    width: u32,
    height: u32,
) -> Option<Pixels> {
    // a compositor that rounds differently makes another size: the frame still starts where the
    // box did
    let covers = if (width, height) == plan.buffer {
        plan.covers
    } else {
        box_transform(
            Rect {
                x: plan.origin.0,
                y: plan.origin.1,
                width: i64::from(width),
                height: i64::from(height),
            },
            transform,
            plan.space.0,
            plan.space.1,
        )
    };
    let (rgba, width, height) = if y_inverted {
        frames::upright(rgba, width, height, Transform::Flipped180)
    } else {
        (rgba, width, height)
    };
    let (rgba, width, height) = frames::upright(rgba, width, height, transform);
    if (i64::from(width), i64::from(height)) != (covers.width, covers.height) {
        return None;
    }
    let side = at(plan.square.width)?;
    let mut out = vec![0_u8; side.checked_mul(side)?.checked_mul(4)?];
    if let Some(shared) = plan.square.intersect(covers) {
        let row_bytes = at(shared.width)?.checked_mul(4)?;
        for y in shared.y..shared.bottom() {
            let from = at(y - covers.y)?
                .checked_mul(at(covers.width)?)?
                .checked_add(at(shared.x - covers.x)?)?
                .checked_mul(4)?;
            let to = at(y - plan.square.y)?
                .checked_mul(side)?
                .checked_add(at(shared.x - plan.square.x)?)?
                .checked_mul(4)?;
            out.get_mut(to..to + row_bytes)?
                .copy_from_slice(rgba.get(from..from + row_bytes)?);
        }
    }
    let side = u32::try_from(side).ok()?;
    Pixels::new(side, side, &out)
}

/// The square's centre pixel as a colour that isn't premultiplied: the pixel under the point.
pub(crate) fn centre_color(pixels: &Pixels) -> Color {
    let (width, height) = (
        at(i64::from(pixels.width())),
        at(i64::from(pixels.height())),
    );
    let centre = width
        .zip(height)
        .and_then(|(width, height)| (height / 2).checked_mul(width)?.checked_add(width / 2))
        .and_then(|pixel| pixel.checked_mul(4))
        .and_then(|offset| pixels.rgba().get(offset..offset + 4));
    let Some(&[red, green, blue, alpha]) = centre else {
        return Color::default();
    };
    if alpha == 0 {
        return Color::default();
    }
    let straight = |channel: u8| {
        let value = (u32::from(channel) * 255 + u32::from(alpha) / 2) / u32::from(alpha);
        u8::try_from(value).unwrap_or(u8::MAX)
    };
    Color {
        red: straight(red),
        green: straight(green),
        blue: straight(blue),
        alpha,
    }
}

/// What the sampler asks the connection to do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    /// Nothing: no frame is wanted, or the one in flight is the one to wait for.
    Wait,
    /// Ask for a frame of the latest point; `damage` is a copy that waits for the output to
    /// change.
    Start { damage: bool },
    /// Let the frame in flight go, which waits for damage at a point left behind, and ask for
    /// one of the latest point at once.
    Replace,
}

/// A frame in flight.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Flight {
    point: Point,
    damage: bool,
}

/// Which frame of the sample is asked for when: one in flight, an immediate copy to its end, the
/// next at the latest point.
#[derive(Debug, Default)]
pub(crate) struct Sampler {
    wanted: Option<Point>,
    followed: bool,
    flight: Option<Flight>,
    /// The point of the frame that came last.
    taken: Option<Point>,
    /// The point whose frame failed: it is not asked for again until the point moves.
    failed: Option<Point>,
    /// The geometry of the output the frames are asked for under.
    geometry: Option<Geometry>,
}

impl Sampler {
    /// How the point's output is now. A change of it (an output turned off and on, another mode
    /// or scale) forgets the failure and lets go of a frame asked for under the old one. Whether
    /// a frame in flight was let go.
    pub(crate) fn observe(&mut self, geometry: Option<Geometry>) -> bool {
        if self.geometry == geometry {
            return false;
        }
        self.geometry = geometry;
        self.failed = None;
        self.taken = None;
        self.flight.take().is_some()
    }

    /// The latest point asked for. Whether it differs from the one before.
    pub(crate) fn set_point(&mut self, point: Point) -> bool {
        if self.wanted.as_ref() == Some(&point) {
            return false;
        }
        self.wanted = Some(point);
        true
    }

    /// Follows the point while a window reads the sample. Following ends with nothing asked for
    /// and nothing taken. Whether the flag changed.
    pub(crate) fn follow(&mut self, followed: bool) -> bool {
        if self.followed == followed {
            return false;
        }
        self.followed = followed;
        self.flight = None;
        self.taken = None;
        self.failed = None;
        true
    }

    pub(crate) fn wanted(&self) -> Option<&Point> {
        self.wanted.as_ref()
    }

    pub(crate) fn step(&self) -> Step {
        let Some(wanted) = self.wanted.as_ref().filter(|_| self.followed) else {
            return Step::Wait;
        };
        match &self.flight {
            Some(flight) if flight.damage && flight.point != *wanted => Step::Replace,
            Some(_) => Step::Wait,
            None if self.failed.as_ref() == Some(wanted) => Step::Wait,
            None => Step::Start {
                damage: self.taken.as_ref() == Some(wanted),
            },
        }
    }

    /// A frame of `point` was asked for.
    pub(crate) fn started(&mut self, point: Point, damage: bool) {
        self.flight = Some(Flight { point, damage });
    }

    /// The frame in flight was let go.
    pub(crate) fn cancelled(&mut self) {
        self.flight = None;
    }

    /// The frame in flight came.
    pub(crate) fn arrived(&mut self) {
        self.taken = self.flight.take().map(|flight| flight.point);
        self.failed = None;
    }

    /// The frame in flight failed.
    pub(crate) fn failed(&mut self) {
        self.failed = self.flight.take().map(|flight| flight.point);
    }
}

#[cfg(test)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the pixel counts of the tests are tiny"
)]
mod tests {
    use super::*;

    fn point(x: i32) -> Point {
        Point::new("OUT".into(), x, 5, 3)
    }

    fn following(point: Point) -> Sampler {
        let mut sampler = Sampler::default();
        sampler.follow(true);
        sampler.set_point(point);
        sampler
    }

    #[test]
    fn the_first_copy_is_immediate_and_an_unchanged_point_copies_with_damage() {
        let mut sampler = following(point(1));
        assert_eq!(sampler.step(), Step::Start { damage: false });
        sampler.started(point(1), false);
        assert_eq!(sampler.step(), Step::Wait, "a copy runs to its end");
        sampler.arrived();
        assert_eq!(sampler.step(), Step::Start { damage: true });
    }

    #[test]
    fn moves_during_an_immediate_copy_coalesce_into_the_next() {
        let mut sampler = following(point(1));
        sampler.started(point(1), false);
        for x in 2..50 {
            sampler.set_point(point(x));
            assert_eq!(sampler.step(), Step::Wait);
        }
        sampler.arrived();
        assert_eq!(sampler.step(), Step::Start { damage: false });
        assert_eq!(sampler.wanted(), Some(&point(49)));
    }

    #[test]
    fn only_a_copy_that_waits_for_damage_is_replaced_by_a_move() {
        let mut sampler = following(point(1));
        sampler.started(point(1), false);
        sampler.arrived();
        sampler.started(point(1), true);
        assert_eq!(sampler.step(), Step::Wait, "the point is the same");
        sampler.set_point(point(2));
        assert_eq!(sampler.step(), Step::Replace);
        sampler.cancelled();
        assert_eq!(sampler.step(), Step::Start { damage: false });
    }

    #[test]
    fn the_same_point_again_is_no_move() {
        let mut sampler = following(point(1));
        assert!(!sampler.set_point(point(1)));
        assert!(sampler.set_point(Point::new("OUT".into(), 1, 5, 4)));
    }

    #[test]
    fn nothing_is_asked_without_a_reader_and_following_ends_with_a_clean_slate() {
        let mut sampler = Sampler::default();
        sampler.set_point(point(1));
        assert_eq!(sampler.step(), Step::Wait, "no reader");
        sampler.follow(true);
        sampler.started(point(1), false);
        sampler.arrived();
        sampler.started(point(1), true);
        assert!(sampler.follow(false));
        assert_eq!(sampler.step(), Step::Wait);
        sampler.follow(true);
        assert_eq!(sampler.step(), Step::Start { damage: false });
    }

    #[test]
    fn a_failed_point_is_not_asked_again_until_it_moves() {
        let mut sampler = following(point(1));
        sampler.started(point(1), false);
        sampler.failed();
        assert_eq!(sampler.step(), Step::Wait);
        sampler.set_point(point(2));
        assert_eq!(sampler.step(), Step::Start { damage: false });
    }

    #[test]
    fn the_size_is_cut_to_what_a_sample_can_be() {
        let size = |size| Point::new("OUT".into(), 0, 0, size).size;
        assert_eq!(
            [
                size(-5),
                size(0),
                size(1),
                size(64),
                size(65),
                size(i32::MAX)
            ],
            [1, 1, 1, 64, 64, 64]
        );
    }

    fn geometry(width: u32, height: u32, scale: f32, transform: Transform) -> Geometry {
        Geometry {
            width,
            height,
            scale,
            transform,
        }
    }

    /// An upright output whose pixel (x, y) is [x, y, 7, 255].
    fn upright_output(width: u32, height: u32) -> Vec<u8> {
        (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [x as u8, y as u8, 7, 255]))
            .collect()
    }

    /// What the compositor makes of the box of `plan` on `output`: the part of the buffer, which
    /// holds the output turned by `transform`.
    fn frame(output: &[u8], geometry: Geometry, plan: &Plan) -> (Vec<u8>, u32, u32) {
        let (buffer, width, height) = frames::upright(
            output.to_vec(),
            geometry.width,
            geometry.height,
            inverse(geometry.transform),
        );
        let scale = geometry.scale;
        let logical = (
            truncated(float(i64::from(geometry.width)) / scale),
            truncated(float(i64::from(geometry.height)) / scale),
        );
        let [x, y, box_width, box_height] = plan.region.map(i64::from);
        let region = Rect {
            x,
            y,
            width: box_width,
            height: box_height,
        };
        let turned = box_transform(region, inverse(geometry.transform), logical.0, logical.1);
        let (left, top) = (
            usize::try_from(truncated(float(turned.x) * scale)).unwrap(),
            usize::try_from(truncated(float(turned.y) * scale)).unwrap(),
        );
        let (columns, rows) = (plan.buffer.0 as usize, plan.buffer.1 as usize);
        assert!(
            left + columns <= width as usize && top + rows <= height as usize,
            "the box ends inside the buffer: {plan:?}"
        );
        let mut out = Vec::new();
        for row in 0..rows {
            let start = ((top + row) * width as usize + left) * 4;
            out.extend_from_slice(&buffer[start..start + columns * 4]);
        }
        (out, plan.buffer.0, plan.buffer.1)
    }

    /// The square the config expects: pixel (px + i, py + j) of the output, transparent outside.
    fn expected(output: &[u8], geometry: Geometry, point: &Point) -> Vec<u8> {
        let (width, reach) = (geometry.width, covering(geometry, logical_size(geometry)).1);
        let size = i64::from(point.size);
        let mut out = Vec::new();
        for j in 0..size {
            for i in 0..size {
                let x = i64::from(point.x) - size / 2 + i;
                let y = i64::from(point.y) - size / 2 + j;
                if (reach.x..reach.right()).contains(&x) && (reach.y..reach.bottom()).contains(&y) {
                    let at = ((y * i64::from(width) + x) * 4) as usize;
                    out.extend_from_slice(&output[at..at + 4]);
                } else {
                    out.extend_from_slice(&[0; 4]);
                }
            }
        }
        out
    }

    fn made(geometry: Geometry, point: &Point) -> Option<Pixels> {
        let output = upright_output(geometry.width, geometry.height);
        let plan = plan(geometry, point)?;
        let (rgba, width, height) = frame(&output, geometry, &plan);
        compose(&plan, geometry.transform, false, rgba, width, height)
    }

    #[test]
    fn the_square_is_the_pixels_around_the_point_at_every_scale_and_turn() {
        let transforms = [
            Transform::Normal,
            Transform::Rotated90,
            Transform::Rotated180,
            Transform::Rotated270,
            Transform::Flipped,
            Transform::Flipped90,
            Transform::Flipped180,
            Transform::Flipped270,
        ];
        for transform in transforms {
            for scale in [1.0, 1.25, 1.5, 2.0, 2.5] {
                let geometry = geometry(61, 47, scale, transform);
                let output = upright_output(61, 47);
                for (x, y) in [
                    (0, 0),
                    (30, 20),
                    (60, 46),
                    (1, 45),
                    (59, 2),
                    (-3, 10),
                    (70, 10),
                    (30, -2),
                ] {
                    for size in [1, 2, 5, 11] {
                        let point = Point::new("OUT".into(), x, y, size);
                        let want = expected(&output, geometry, &point);
                        let got = made(geometry, &point);
                        let clipped = want.iter().all(|byte| *byte == 0);
                        match got {
                            Some(pixels) => assert_eq!(
                                pixels.rgba(),
                                &want[..],
                                "{transform:?} scale {scale} point ({x}, {y}) size {size}"
                            ),
                            None => assert!(
                                clipped,
                                "{transform:?} scale {scale} ({x}, {y}) size {size}"
                            ),
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_box_at_a_fractional_scale_covers_what_truncation_leaves_out() {
        // pixels 5 to 15 start at logical 3 (physical 4) and end at 11 (16.5): 8 logical pixels,
        // where 7 would leave 10 physical ones and the square's last column out
        let plan = plan(
            geometry(30, 30, 1.5, Transform::Normal),
            &Point::new("OUT".into(), 10, 10, 11),
        )
        .unwrap();
        assert_eq!(plan.buffer, (12, 12));
        assert_eq!(plan.region, [3, 3, 8, 8]);
        assert!(plan.covers.contains(plan.square));
    }

    #[test]
    fn a_point_off_the_output_makes_no_box() {
        let geometry = geometry(20, 20, 1.0, Transform::Normal);
        assert_eq!(plan(geometry, &Point::new("OUT".into(), -10, 5, 5)), None);
        assert_eq!(plan(geometry, &Point::new("OUT".into(), 5, 100, 5)), None);
        assert_eq!(
            plan(
                Geometry {
                    scale: 0.0,
                    ..geometry
                },
                &Point::new("OUT".into(), 5, 5, 5)
            ),
            None
        );
        assert_eq!(
            plan(
                Geometry {
                    scale: f32::NAN,
                    ..geometry
                },
                &Point::new("OUT".into(), 5, 5, 5)
            ),
            None
        );
    }

    #[test]
    fn the_box_stays_inside_the_output_at_its_edge() {
        let plan = plan(
            geometry(20, 20, 1.0, Transform::Normal),
            &Point::new("OUT".into(), 0, 0, 11),
        )
        .unwrap();
        assert_eq!(plan.region, [0, 0, 6, 6]);
        let plan = super::plan(
            geometry(20, 20, 1.0, Transform::Normal),
            &Point::new("OUT".into(), 19, 19, 11),
        )
        .unwrap();
        assert_eq!(plan.region, [14, 14, 6, 6]);
    }

    #[test]
    fn a_frame_of_another_size_than_predicted_is_cropped_where_the_box_began() {
        let geometry = geometry(20, 20, 1.0, Transform::Normal);
        let output = upright_output(20, 20);
        let point = Point::new("OUT".into(), 10, 10, 3);
        let plan = plan(geometry, &point).unwrap();
        // the compositor made the box one pixel wider and taller than predicted
        let (columns, rows) = (plan.buffer.0 as usize + 1, plan.buffer.1 as usize + 1);
        let [left, top, ..] = plan.region;
        let mut frame = Vec::new();
        for y in 0..rows {
            let start = ((top as usize + y) * 20 + left as usize) * 4;
            frame.extend_from_slice(&output[start..start + columns * 4]);
        }
        let pixels = compose(
            &plan,
            Transform::Normal,
            false,
            frame,
            columns as u32,
            rows as u32,
        )
        .unwrap();
        assert_eq!(pixels.rgba(), &expected(&output, geometry, &point)[..]);
    }

    #[test]
    fn the_scale_is_the_one_the_compositor_rounds_to_and_not_the_one_announced() {
        // sway rounds to 120ths, and the announced fixed-point number is 1/256 steps off
        for (announced, held) in [
            (1.199_218_75, 1.2_f32),
            (1.25, 1.25),
            (1.5, 1.5),
            (2.0, 2.0),
            (1.1, 1.1),
        ] {
            assert_eq!(wlroots_scale(announced), held, "{announced}");
        }
        // 10 logical pixels at 1.2 are 12 physical ones, where 1.19921875 makes 11
        let held = wlroots_scale(1.199_218_75);
        let region = Rect {
            x: 3,
            y: 3,
            width: 10,
            height: 10,
        };
        let at = |scale: f32| {
            covering(geometry(100, 100, scale, Transform::Normal), region)
                .0
                .width
        };
        assert_eq!((at(held), at(1.199_218_8)), (12, 11));
    }

    #[test]
    fn the_box_at_one_point_two_and_one_point_two_five_is_what_the_compositor_makes() {
        for scale in [1.2_f32, 1.25] {
            let geometry = geometry(61, 47, wlroots_scale(f64::from(scale)), Transform::Normal);
            let output = upright_output(61, 47);
            for x in [0, 7, 30, 54, 60] {
                let point = Point::new("OUT".into(), x, 20, 11);
                let plan = plan(geometry, &point).unwrap();
                let (rgba, width, height) = frame(&output, geometry, &plan);
                let pixels = compose(&plan, Transform::Normal, false, rgba, width, height).unwrap();
                assert_eq!(
                    pixels.rgba(),
                    &expected(&output, geometry, &point)[..],
                    "{scale} {x}"
                );
            }
        }
    }

    #[test]
    fn a_change_of_the_output_forgets_a_failure_and_lets_go_of_a_frame_asked_under_the_old_one() {
        let one = geometry(100, 100, 1.0, Transform::Normal);
        let other = geometry(200, 100, 1.0, Transform::Normal);
        let mut sampler = following(point(1));
        sampler.observe(Some(one));
        sampler.started(point(1), false);
        sampler.failed();
        assert_eq!(sampler.step(), Step::Wait);
        assert!(!sampler.observe(Some(one)), "the same output");
        assert_eq!(sampler.step(), Step::Wait);
        sampler.observe(Some(other));
        assert_eq!(sampler.step(), Step::Start { damage: false });
        // an output turned off lets go of a copy that waits for damage
        sampler.started(point(1), true);
        assert!(sampler.observe(None));
        assert_eq!(sampler.step(), Step::Start { damage: false });
    }

    #[test]
    fn a_y_inverted_frame_is_turned_back() {
        let geometry = geometry(10, 10, 1.0, Transform::Normal);
        let output = upright_output(10, 10);
        let point = Point::new("OUT".into(), 5, 5, 3);
        let plan = plan(geometry, &point).unwrap();
        let (rgba, width, height) = frame(&output, geometry, &plan);
        let (flipped, ..) = frames::upright(rgba, width, height, Transform::Flipped180);
        let pixels = compose(&plan, Transform::Normal, true, flipped, width, height).unwrap();
        assert_eq!(pixels.rgba(), &expected(&output, geometry, &point)[..]);
    }

    #[test]
    fn the_centre_colour_is_the_pixel_under_the_point_and_not_premultiplied() {
        let mut rgba = vec![0_u8; 3 * 3 * 4];
        rgba[16..20].copy_from_slice(&[50, 100, 150, 255]);
        let opaque = Pixels::new(3, 3, &rgba).unwrap();
        assert_eq!(
            centre_color(&opaque),
            Color {
                red: 50,
                green: 100,
                blue: 150,
                alpha: 255
            }
        );
        rgba[16..20].copy_from_slice(&[50, 100, 150, 200]);
        let half = Pixels::new(3, 3, &rgba).unwrap();
        assert_eq!(
            centre_color(&half),
            Color {
                red: 64,
                green: 128,
                blue: 191,
                alpha: 200
            }
        );
        assert_eq!(
            centre_color(&Pixels::new(2, 2, &[255; 16]).unwrap()).red,
            255
        );
        let clear = Pixels::new(1, 1, &[0; 4]).unwrap();
        assert_eq!(centre_color(&clear), Color::default());
    }

    #[test]
    fn an_even_square_has_its_point_at_the_pixel_after_the_middle() {
        let geometry = geometry(10, 10, 1.0, Transform::Normal);
        let point = Point::new("OUT".into(), 4, 6, 4);
        let pixels = made(geometry, &point).unwrap();
        let [red, green, ..] = *centre_pixel(&pixels);
        assert_eq!((red, green), (4, 6));
    }

    fn centre_pixel(pixels: &Pixels) -> &[u8; 4] {
        let side = pixels.width() as usize;
        let at = ((side / 2) * side + side / 2) * 4;
        pixels.rgba()[at..at + 4].try_into().unwrap()
    }
}
