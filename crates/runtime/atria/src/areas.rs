//! Finds the `BlurArea` and `InputRegion` elements of a window.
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

/// The elements' names in the library.
const BLUR_AREA: &str = "BlurArea";
const INPUT_REGION: &str = "InputRegion";

/// The globals every `BlurArea` and every `InputRegion` references, which tell whether a window
/// has any.
pub(crate) const BLUR_GLOBAL: &str = "BlurAreas";
pub(crate) const INPUT_GLOBAL: &str = "InputRegions";

/// What to look for.
#[derive(Clone, Copy)]
pub(crate) struct Wanted {
    pub(crate) blur: bool,
    pub(crate) input: bool,
}

/// What `window` has now, in logical pixels of the window.
#[derive(Default)]
pub(crate) struct Found {
    pub(crate) blur: Vec<BlurRegion>,
    pub(crate) input: Vec<Rect>,
}

/// The `BlurArea`s and `InputRegion`s of `window`, each cut by the elements that clip it and by
/// the window, none for one that isn't visible. A blur corner the cut reached is square.
pub(crate) fn find(window: &slint::Window, wanted: Wanted) -> Found {
    let mut found = Found::default();
    let Some(tree) = WindowInner::from_pub(window).try_component() else {
        return found;
    };
    let size = window.size().to_logical(window.scale_factor());
    let bounds = LogicalRect::from_size(LogicalSize::new(size.width, size.height));
    ItemRc::new_root(tree.clone()).visit_descendants(|item| {
        if !is_rectangle(item) {
            return ControlFlow::<()>::Continue(());
        }
        let is_named = |wanted_name: bool, name: &str| wanted_name && has_element(item, name);
        let blur = is_named(wanted.blur, BLUR_AREA);
        let input = is_named(wanted.input, INPUT_REGION);
        if (blur || input)
            && item.is_visible()
            && let Some(cut) = Cut::of(item, &tree, &bounds)
        {
            if input {
                found.input.push(cut.rect());
            }
            if blur {
                found.blur.push(cut.blur_region(item));
            }
        }
        ControlFlow::Continue(())
    });
    found
}

fn is_rectangle(item: &ItemRc) -> bool {
    item.downcast::<Rectangle>().is_some()
        || item.downcast::<BorderRectangle>().is_some()
        || item.downcast::<BasicBorderRectangle>().is_some()
        || item.downcast::<Empty>().is_some()
        || item.downcast::<Clip>().is_some()
}

/// Whether one of the elements `item` came from is called `name`.
fn has_element(item: &ItemRc, name: &str) -> bool {
    (0..item.element_count().unwrap_or(0)).any(|index| {
        item.element_type_names_and_ids(index)
            .is_some_and(|names| names.iter().any(|(element, _)| element == name))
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

/// An item's bounding box under transforms, and what is left of it after the clips around it and
/// the window.
struct Cut {
    whole: LogicalRect,
    cut: LogicalRect,
}

impl Cut {
    fn of(item: &ItemRc, tree: &ItemTreeRc, bounds: &LogicalRect) -> Option<Self> {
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
        Some(Self { whole, cut })
    }

    fn rect(&self) -> Rect {
        Rect {
            x: rounded(self.cut.origin.x),
            y: rounded(self.cut.origin.y),
            width: pixels(self.cut.size.width),
            height: pixels(self.cut.size.height),
        }
    }

    /// The region with `item`'s radii, but for the corners the cut reached.
    fn blur_region(&self, item: &ItemRc) -> BlurRegion {
        let [top_left, top_right, bottom_right, bottom_left] = radii(item);
        let left = self.cut.min_x() <= self.whole.min_x();
        let right = self.cut.max_x() >= self.whole.max_x();
        let top = self.cut.min_y() <= self.whole.min_y();
        let bottom = self.cut.max_y() >= self.whole.max_y();
        let keep = |radius: f32, kept: bool| if kept { pixels(radius) } else { 0 };
        BlurRegion {
            rect: self.rect(),
            radii: [
                keep(top_left, top && left),
                keep(top_right, top && right),
                keep(bottom_right, bottom && right),
                keep(bottom_left, bottom && left),
            ],
        }
    }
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
