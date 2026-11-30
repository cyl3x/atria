//! Finds the `BlurArea` elements of a window, which the compositor blurs behind.
//!
//! The interpreter compiles with debug info, so an item still knows the names of the elements it
//! came from. Only the items a `Rectangle` becomes are asked: a plain one, one with a radius or a
//! border, one that clips, and an empty one (no background, no border) which is an `Empty`.

use std::ops::ControlFlow;

use atria_wayland::{BlurRegion, Rect};
use i_slint_core::{
    item_rendering::RenderBorderRectangle,
    item_tree::{ItemTreeRc, ParentItemTraversalMode},
    items::{BasicBorderRectangle, BorderRectangle, Clip, Empty, ItemRc, Rectangle},
    lengths::{LogicalRect, LogicalSize},
    window::WindowInner,
};

/// The element's name in the library.
const NAME: &str = "BlurArea";

/// The global every `BlurArea` references, which tells whether a window has any.
pub(crate) const GLOBAL: &str = "BlurAreas";

/// The regions of `window`'s `BlurArea`s, in logical pixels of the window: each cut by the
/// elements that clip it and by the window, none for one that isn't visible. A corner the cut
/// reached is square.
pub(crate) fn regions(window: &slint::Window) -> Vec<BlurRegion> {
    let Some(tree) = WindowInner::from_pub(window).try_component() else {
        return Vec::new();
    };
    let size = window.size().to_logical(window.scale_factor());
    let bounds = LogicalRect::from_size(LogicalSize::new(size.width, size.height));
    let mut found = Vec::new();
    ItemRc::new_root(tree.clone()).visit_descendants(|item| {
        if is_blur_area(item) && item.is_visible() {
            found.extend(region(item, &tree, &bounds));
        }
        ControlFlow::<()>::Continue(())
    });
    found
}

fn is_blur_area(item: &ItemRc) -> bool {
    let rectangle = item.downcast::<Rectangle>().is_some()
        || item.downcast::<BorderRectangle>().is_some()
        || item.downcast::<BasicBorderRectangle>().is_some()
        || item.downcast::<Empty>().is_some()
        || item.downcast::<Clip>().is_some();
    rectangle
        && (0..item.element_count().unwrap_or(0)).any(|index| {
            item.element_type_names_and_ids(index)
                .is_some_and(|names| names.iter().any(|(name, _)| name == NAME))
        })
}

/// The corner radii of `item`, clockwise from the top left.
fn radii(item: &ItemRc) -> [f32; 4] {
    let radius = if let Some(rectangle) = item.downcast::<BorderRectangle>() {
        RenderBorderRectangle::border_radius(rectangle.as_pin_ref())
    } else if let Some(rectangle) = item.downcast::<BasicBorderRectangle>() {
        RenderBorderRectangle::border_radius(rectangle.as_pin_ref())
    } else {
        return [0.0; 4];
    };
    [
        radius.top_left,
        radius.top_right,
        radius.bottom_right,
        radius.bottom_left,
    ]
}

/// The window rectangle of `item`: its bounding box under transforms, cut by the clips around it
/// and by `bounds`.
fn region(item: &ItemRc, tree: &ItemTreeRc, bounds: &LogicalRect) -> Option<BlurRegion> {
    let whole = item
        .transform_to_item_tree(tree)
        .outer_transformed_rect(&item.geometry().cast())
        .cast::<f32>();
    let mut cut = whole.intersection(bounds)?;
    let mut parent = item.parent_item(ParentItemTraversalMode::StopAtPopups);
    while let Some(ancestor) = parent {
        if ancestor.borrow().as_ref().clips_children() {
            let clip = ancestor
                .transform_to_item_tree(tree)
                .outer_transformed_rect(&ancestor.geometry().cast())
                .cast::<f32>();
            cut = cut.intersection(&clip)?;
        }
        parent = ancestor.parent_item(ParentItemTraversalMode::StopAtPopups);
    }
    let [top_left, top_right, bottom_right, bottom_left] = radii(item);
    let left = cut.min_x() <= whole.min_x();
    let right = cut.max_x() >= whole.max_x();
    let top = cut.min_y() <= whole.min_y();
    let bottom = cut.max_y() >= whole.max_y();
    let keep = |radius: f32, kept: bool| if kept { pixels(radius) } else { 0 };
    Some(BlurRegion {
        rect: Rect {
            x: rounded(cut.origin.x),
            y: rounded(cut.origin.y),
            width: pixels(cut.size.width),
            height: pixels(cut.size.height),
        },
        radii: [
            keep(top_left, top && left),
            keep(top_right, top && right),
            keep(bottom_right, bottom && right),
            keep(bottom_left, bottom && left),
        ],
    })
}

/// `length` as whole pixels; none for a negative or not-a-number one.
fn pixels(length: f32) -> u32 {
    u32::try_from(rounded(length)).unwrap_or(0)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "rounded and clamped to far beyond any window first"
)]
fn rounded(length: f32) -> i32 {
    length.round().clamp(-1e9, 1e9) as i32
}
