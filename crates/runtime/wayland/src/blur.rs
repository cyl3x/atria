//! Blur regions: the protocol takes rectangles, so a rounded one is sent as strips.

use crate::Rect;

/// The largest corner radius, in logical pixels, that is followed; a larger one is cut to it. A
/// region sends one rectangle per row of its top and of its bottom corners.
pub const MAX_RADIUS: u32 = 256;

/// A rectangle of a surface whose background is blurred, with rounded corners.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BlurRegion {
    /// The rectangle, in logical pixels from the surface's top-left corner.
    pub rect: Rect,
    /// The radii of the corners, clockwise from the top left; a radius over half the shorter side
    /// or [`MAX_RADIUS`] is cut to it.
    pub radii: [u32; 4],
}

impl BlurRegion {
    /// The rectangles that fill the region's rounded rectangle: one per pixel row of its
    /// corners, following the arcs, and the straight middle. Every rectangle lies inside the
    /// rounded rectangle, they don't overlap, and a pixel that lies wholly inside it is covered.
    /// Empty for a region without area.
    pub fn strips(&self) -> Vec<Rect> {
        let Rect {
            x,
            y,
            width,
            height,
        } = self.rect;
        if width == 0 || height == 0 {
            return Vec::new();
        }
        let [top_left, top_right, bottom_right, bottom_left] = self.clamped_radii();
        let top = top_left.max(top_right);
        let bottom = bottom_left.max(bottom_right);
        let mut strips = Vec::with_capacity((top + bottom) as usize + 1);
        let mut push = |row: u32, left: u32, right: u32| {
            strips.push(Rect {
                x: x.saturating_add_unsigned(left),
                y: y.saturating_add_unsigned(row),
                width: width.saturating_sub(left + right),
                height: 1,
            });
        };
        for row in 0..top {
            push(row, inset(top_left, row), inset(top_right, row));
        }
        for row in 0..bottom {
            let from_bottom = row;
            push(
                height - 1 - from_bottom,
                inset(bottom_left, from_bottom),
                inset(bottom_right, from_bottom),
            );
        }
        strips.push(Rect {
            x,
            y: y.saturating_add_unsigned(top),
            width,
            height: height - top - bottom,
        });
        strips.retain(|strip| strip.width > 0 && strip.height > 0);
        strips
    }

    /// `radii` cut to what the shape allows.
    fn clamped_radii(&self) -> [u32; 4] {
        let most = (self.rect.width / 2)
            .min(self.rect.height / 2)
            .min(MAX_RADIUS);
        self.radii.map(|radius| radius.min(most))
    }
}

/// How far the arc of a corner of `radius` is from the side at pixel `row` (counted from the
/// side): the least whole inset from where the row's outer edge is inside the circle.
fn inset(radius: u32, row: u32) -> u32 {
    if row >= radius {
        return 0;
    }
    let reach = u64::from(row) * u64::from(2 * radius - row);
    radius - u32::try_from(reach.isqrt()).unwrap_or(radius).min(radius)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const fn region(width: u32, height: u32, radius: u32) -> BlurRegion {
        BlurRegion {
            rect: Rect {
                x: 10,
                y: 20,
                width,
                height,
            },
            radii: [radius; 4],
        }
    }

    /// Whether the point is inside the region's rounded rectangle, in doubled coordinates so
    /// that the arcs' centres are whole.
    fn inside(region: &BlurRegion, px: i64, py: i64) -> bool {
        let r = &region.rect;
        let [top_left, top_right, bottom_right, bottom_left] =
            region.clamped_radii().map(i64::from);
        let (left, top) = (i64::from(r.x) * 2, i64::from(r.y) * 2);
        let (right, bottom) = (left + i64::from(r.width) * 2, top + i64::from(r.height) * 2);
        if px < left || px > right || py < top || py > bottom {
            return false;
        }
        // the centre of the arc a point in a corner's square belongs to
        let corner = |radius: i64, cx: i64, cy: i64, in_square: bool| {
            in_square.then(|| (px - cx).pow(2) + (py - cy).pow(2) <= (2 * radius).pow(2))
        };
        [
            corner(
                top_left,
                left + 2 * top_left,
                top + 2 * top_left,
                px < left + 2 * top_left && py < top + 2 * top_left,
            ),
            corner(
                top_right,
                right - 2 * top_right,
                top + 2 * top_right,
                px > right - 2 * top_right && py < top + 2 * top_right,
            ),
            corner(
                bottom_right,
                right - 2 * bottom_right,
                bottom - 2 * bottom_right,
                px > right - 2 * bottom_right && py > bottom - 2 * bottom_right,
            ),
            corner(
                bottom_left,
                left + 2 * bottom_left,
                bottom - 2 * bottom_left,
                px < left + 2 * bottom_left && py > bottom - 2 * bottom_left,
            ),
        ]
        .into_iter()
        .flatten()
        .all(|within| within)
    }

    fn corners(rect: &Rect) -> [(i64, i64); 4] {
        let (x, y) = (i64::from(rect.x) * 2, i64::from(rect.y) * 2);
        let (w, h) = (i64::from(rect.width) * 2, i64::from(rect.height) * 2);
        [(x, y), (x + w, y), (x, y + h), (x + w, y + h)]
    }

    proptest! {
        #[test]
        fn the_strips_are_disjoint_inside_the_shape_and_cover_every_whole_pixel_in_it(
            width in 0u32..70,
            height in 0u32..70,
            radii in proptest::array::uniform4(0u32..90),
        ) {
            let region = BlurRegion { radii, ..region(width, height, 0) };
            let strips = region.strips();
            for strip in &strips {
                prop_assert!(strip.width > 0 && strip.height > 0);
                for (px, py) in corners(strip) {
                    prop_assert!(inside(&region, px, py), "{strip:?} leaves the shape");
                }
            }
            let covered = |x: i32, y: i32| {
                strips.iter().filter(|s| {
                    let (right, bottom) = (i64::from(s.x) + i64::from(s.width), i64::from(s.y) + i64::from(s.height));
                    x >= s.x && y >= s.y && i64::from(x) < right && i64::from(y) < bottom
                }).count()
            };
            for x in 9..11 + i32::try_from(width).unwrap_or(0) {
                for y in 19..21 + i32::try_from(height).unwrap_or(0) {
                    let count = covered(x, y);
                    prop_assert!(count <= 1, "pixel {x},{y} is covered {count} times");
                    let cell = Rect { x, y, width: 1, height: 1 };
                    if corners(&cell).iter().all(|&(px, py)| inside(&region, px, py)) {
                        prop_assert_eq!(count, 1, "pixel {},{} is inside and uncovered", x, y);
                    }
                }
            }
        }

        #[test]
        fn a_hostile_region_makes_a_bounded_list(
            x in any::<i32>(),
            y in any::<i32>(),
            width in any::<u32>(),
            height in any::<u32>(),
            radii in proptest::array::uniform4(any::<u32>()),
        ) {
            let strips = BlurRegion { rect: Rect { x, y, width, height }, radii }.strips();
            prop_assert!(strips.len() <= 2 * MAX_RADIUS as usize + 1);
        }
    }

    #[test]
    fn a_region_without_a_radius_is_its_rectangle() {
        assert_eq!(region(30, 8, 0).strips(), [region(30, 8, 0).rect]);
    }

    #[test]
    fn a_region_without_area_has_no_strips() {
        assert_eq!(region(0, 8, 4).strips().len(), 0);
        assert_eq!(region(8, 0, 4).strips().len(), 0);
    }

    #[test]
    fn a_row_the_arc_leaves_no_width_makes_no_strip() {
        assert_eq!(region(2, 2, 1).strips().len(), 0);
    }

    #[test]
    fn a_radius_beyond_half_the_shorter_side_makes_a_stadium() {
        let strips = region(40, 10, 100).strips();
        assert_eq!(strips.len(), 10);
        assert_eq!(strips.first().map(|top| top.width), Some(30));
    }

    #[test]
    fn each_corner_keeps_its_own_radius() {
        let region = BlurRegion {
            radii: [0, 4, 0, 8],
            ..region(40, 30, 0)
        };
        let strips = region.strips();
        let row = |y: i32| strips.iter().find(|strip| strip.y == y).copied();
        // the sharp top left starts at the left edge, the rounded top right is cut in
        assert_eq!(row(20).map(|strip| (strip.x, strip.width)), Some((10, 36)));
        // the rounded bottom left is cut in, the sharp bottom right reaches the right edge
        assert_eq!(row(49).map(|strip| (strip.x, strip.width)), Some((18, 32)));
    }
}
