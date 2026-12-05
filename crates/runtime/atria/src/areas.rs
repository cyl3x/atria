//! Finds the `BlurArea` and `InputRegion` elements of a window.
//!
//! The interpreter compiles with debug info, so an item still knows the names of the elements it
//! came from. Only the items a `Rectangle` becomes are asked: a plain one, one with a radius or a
//! border, one that clips, and an empty one (no background, no border) which is an `Empty`.

use std::collections::HashMap;
use std::ops::ControlFlow;

use atria_wayland::{BlurRegion, Rect};
use i_slint_core::{
    item_rendering::RenderBorderRectangle,
    item_tree::{ItemTreeRc, ItemTreeWeak, ParentItemTraversalMode},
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

const COMPUTED: u8 = 1;
const IS_BLUR: u8 = 2;
const IS_INPUT: u8 = 4;

/// What each item is, remembered across frames: which of the items a window's tree has are areas
/// changes only when an item tree is created or dropped, so the element names are asked once per
/// item.
///
/// A tree is keyed by its allocation, which the entry's weak reference keeps from being reused
/// by another tree.
#[derive(Default)]
pub(crate) struct Kinds {
    trees: HashMap<usize, Tree>,
    generation: u64,
}

struct Tree {
    /// Holds the allocation, so its address names no other tree.
    _alive: ItemTreeWeak,
    seen: u64,
    /// Flags by item index, 0 for an item not looked at yet.
    flags: Vec<u8>,
}

impl Kinds {
    fn flags(&mut self, item: &ItemRc, seen: &mut usize) -> u8 {
        let tree = item.item_tree();
        let key = std::ptr::from_ref(&**tree).cast::<u8>() as usize;
        let entry = self.trees.entry(key).or_insert_with(|| Tree {
            _alive: ItemTreeRc::downgrade(tree),
            seen: 0,
            flags: Vec::new(),
        });
        if entry.seen != self.generation {
            entry.seen = self.generation;
            *seen += 1;
        }
        let index = item.index() as usize;
        if let Some(&flags) = entry.flags.get(index).filter(|flags| **flags != 0) {
            return flags;
        }
        let mut flags = COMPUTED;
        if is_rectangle(item) {
            if has_element(item, BLUR_AREA) {
                flags |= IS_BLUR;
            }
            if has_element(item, INPUT_REGION) {
                flags |= IS_INPUT;
            }
        }
        if entry.flags.len() <= index {
            entry.flags.resize(index + 1, 0);
        }
        if let Some(slot) = entry.flags.get_mut(index) {
            *slot = flags;
        }
        flags
    }

    /// Forgets the trees `find` didn't reach: they are dropped or out of the window.
    fn forget_unseen(&mut self, seen: usize) {
        if seen < self.trees.len() {
            let generation = self.generation;
            self.trees.retain(|_, tree| tree.seen == generation);
        }
    }
}

/// The `BlurArea`s and `InputRegion`s of `window`, each cut by the elements that clip it and by
/// the window, none for one that isn't visible. A blur corner the cut reached is square.
pub(crate) fn find(window: &slint::Window, wanted: Wanted, kinds: &mut Kinds) -> Found {
    let mut found = Found::default();
    let Some(tree) = WindowInner::from_pub(window).try_component() else {
        return found;
    };
    let size = window.size().to_logical(window.scale_factor());
    let bounds = LogicalRect::from_size(LogicalSize::new(size.width, size.height));
    kinds.generation += 1;
    let mut seen = 0;
    ItemRc::new_root(tree.clone()).visit_descendants(|item| {
        let flags = kinds.flags(item, &mut seen);
        let blur = wanted.blur && flags & IS_BLUR != 0;
        let input = wanted.input && flags & IS_INPUT != 0;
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
        ControlFlow::<()>::Continue(())
    });
    kinds.forget_unseen(seen);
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
