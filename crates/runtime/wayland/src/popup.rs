//! Popups: Slint's `PopupWindow` as an `xdg_popup` of the surface it opens from. This module owns
//! what the platform reads from Slint about an open popup (how it closes, the element that opened
//! it) and where the popup goes relative to its parent; the Wayland objects are `crate::state`'s.
//!
//! Slint keeps its open popups in the window whose `create_child_window_adapter` hook made them
//! (the root window with the interpreter, the parent popup in compiled code); the popup's position
//! is relative to the window of the element that opened it, which is its `xdg_popup` parent.

use std::rc::Rc;

use i_slint_core::{
    item_tree::ParentItemTraversalMode,
    items::{FocusScope, PopupClosePolicy, TextInput},
    window::{PopupWindowLocation, WindowInner, WindowKind},
};
use slint::platform::WindowAdapter;
use wayland_client::Proxy;
use wayland_protocols::xdg::shell::client::xdg_positioner::{
    Anchor, ConstraintAdjustment, Gravity, XdgPositioner,
};

use crate::{
    Rect,
    scale::{ceil_u32, round_i32, to_i32},
    window::LayerWindow,
};

/// What Slint keeps about an open popup that its surface needs.
pub(crate) struct Opened {
    /// Closes on a click outside it, so the compositor may dismiss it on one.
    pub(crate) dismissable: bool,
    /// The window of the element that opened it, and that element's rectangle there.
    pub(crate) opener: Option<(Rc<dyn WindowAdapter>, Rect)>,
}

impl Opened {
    /// Slint's record of `popup`, which `owner` made; `None` once Slint closed it.
    pub(crate) fn of(owner: &LayerWindow, popup: &LayerWindow) -> Option<Self> {
        let inner = WindowInner::from_pub(owner.window());
        let (close_policy, opener) = {
            let popups = inner.active_popups();
            let record = popups.iter().find(|record| is(&record.location, popup))?;
            (record.close_policy, record.parent_item.clone())
        };
        let opener = opener.upgrade().and_then(|item| {
            let window = item.window_adapter()?;
            let geometry = item.geometry();
            let origin = item.map_to_native_window(geometry.origin);
            let rect = Rect {
                x: round_i32(origin.x),
                y: round_i32(origin.y),
                width: ceil_u32(geometry.size.width),
                height: ceil_u32(geometry.size.height),
            };
            Some((window, rect))
        });
        Some(Self {
            dismissable: close_policy != PopupClosePolicy::NoAutoClose,
            opener,
        })
    }
}

/// Lets the pointer reach the windows below a popup that closes on no click.
///
/// Slint routes a window's pointer input to its topmost popup and drops it when the pointer is
/// elsewhere, hover included, except for tooltips. A popup without a grab, which only the
/// config closes (`no-auto-close`: tooltips, peeks), would freeze the parent's hover, clicks, and
/// scrolls for as long as it's open; Slint's own tooltip kind is what it skips when routing.
pub(crate) fn pass_input_through(owner: &LayerWindow, popup: &LayerWindow) {
    let inner = WindowInner::from_pub(owner.window());
    let mut popups = inner.active_popups.borrow_mut();
    if let Some(record) = popups.iter_mut().find(|record| is(&record.location, popup))
        && record.close_policy == PopupClosePolicy::NoAutoClose
        && matches!(record.window_kind, WindowKind::Popup)
    {
        record.window_kind = WindowKind::ToolTip;
    }
}

/// Closes `popup`, which `owner` made, on Slint's side, as when the compositor dismissed it or
/// its parent went; nothing when Slint closed it already. Slint hides it through its adapter.
pub(crate) fn close(owner: &LayerWindow, popup: &LayerWindow) {
    let inner = WindowInner::from_pub(owner.window());
    let id = inner
        .active_popups()
        .iter()
        .find(|record| is(&record.location, popup))
        .map(|record| record.popup_id);
    if let Some(id) = id {
        inner.close_popup(id);
    }
}

/// Whether Escape closes `popup`: Slint closes a popup that closes on clicks when Escape reaches
/// no element, but looks for it in the popup's own window, where it isn't. Only a popup that is
/// sure not to take the key itself is closed: one without a focused element, or whose focused
/// element is a text field with no `FocusScope` around it (a text field passes Escape on).
pub(crate) fn closes_on_escape(owner: &LayerWindow, popup: &LayerWindow) -> bool {
    let focused = WindowInner::from_pub(popup.window())
        .focus_item
        .borrow()
        .upgrade();
    let passes_escape_on = focused.is_none_or(|item| {
        item.downcast::<TextInput>().is_some()
            && std::iter::successors(Some(item), |item| {
                item.parent_item(ParentItemTraversalMode::StopAtPopups)
            })
            .all(|item| item.downcast::<FocusScope>().is_none())
    });
    passes_escape_on && Opened::of(owner, popup).is_some_and(|opened| opened.dismissable)
}

fn is(location: &PopupWindowLocation, popup: &LayerWindow) -> bool {
    matches!(location, PopupWindowLocation::TopLevel(adapter)
        if std::ptr::addr_eq(Rc::as_ptr(adapter), std::ptr::from_ref(popup)))
}

/// The largest offset, in logical pixels, that still counts as a gap beside the opener; a popup
/// further off is never flipped.
const FLIP_GAP: i32 = 16;

/// Where a popup goes in its parent, in the parent's logical pixels: against the element that
/// opened it (the anchor rectangle), so the compositor can flip it to that element's other side
/// when it's a gap away, or slide it along when an output edge is in the way; unconstrained,
/// exactly where Slint asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Placement {
    anchor_rect: Rect,
    anchor: Anchor,
    gravity: Gravity,
    offset: (i32, i32),
    size: (u32, u32),
}

impl Placement {
    /// A popup of `size` at `position` in a parent of `parent_size`, opened from `opener`.
    pub(crate) fn new(
        opener: Rect,
        position: (i32, i32),
        size: (u32, u32),
        parent_size: (u32, u32),
    ) -> Self {
        let opener = inside(opener, parent_size);
        let size = (size.0.max(1), size.1.max(1));
        let (horizontal, x) = side(opener.x, opener.width, position.0, size.0);
        let (vertical, y) = side(opener.y, opener.height, position.1, size.1);
        let (anchor, gravity) = corners(horizontal, vertical);
        Self {
            anchor_rect: opener,
            anchor,
            gravity,
            offset: (x, y),
            size,
        }
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        self.size
    }

    /// What the compositor may do when the popup leaves the output. A flip mirrors the popup
    /// around the anchor rectangle but not its offset, so it only fits a popup that sits a gap
    /// away from its opener: further out, Slint placed it deliberately (a tooltip under a
    /// module, far from the element that holds the popup), and a flip would throw it by that
    /// offset. Sliding keeps it as close as the output allows.
    fn adjustment(&self) -> ConstraintAdjustment {
        let mut adjustment = ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY;
        if self.offset.0.abs() <= FLIP_GAP {
            adjustment |= ConstraintAdjustment::FlipX;
        }
        if self.offset.1.abs() <= FLIP_GAP {
            adjustment |= ConstraintAdjustment::FlipY;
        }
        adjustment
    }

    /// Writes the placement to a positioner, reactive where the compositor supports it, so the
    /// popup follows its parent when that moves.
    pub(crate) fn apply(&self, positioner: &XdgPositioner) {
        let Rect {
            x,
            y,
            width,
            height,
        } = self.anchor_rect;
        positioner.set_size(to_i32(self.size.0), to_i32(self.size.1));
        positioner.set_anchor_rect(x, y, to_i32(width), to_i32(height));
        positioner.set_anchor(self.anchor);
        positioner.set_gravity(self.gravity);
        positioner.set_offset(self.offset.0, self.offset.1);
        positioner.set_constraint_adjustment(self.adjustment());
        if positioner.version() >= 3 {
            positioner.set_reactive();
        }
    }
}

/// Which side of the element that opened it a popup is on, along one axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Before,
    Over,
    After,
}

/// The side of `start..start + length` that `popup_start..popup_start + popup_length` is on, and
/// its offset from the edge the popup is anchored to: the far edge for `After`, the near one
/// otherwise.
fn side(start: i32, length: u32, popup_start: i32, popup_length: u32) -> (Side, i32) {
    let end = start.saturating_add(to_i32(length));
    let popup_end = popup_start.saturating_add(to_i32(popup_length));
    if popup_start >= end {
        (Side::After, popup_start.saturating_sub(end))
    } else if popup_end <= start {
        (Side::Before, popup_end.saturating_sub(start))
    } else {
        (Side::Over, popup_start.saturating_sub(start))
    }
}

/// The anchor on the element and the direction the popup grows from it: a popup before the
/// element grows backwards from its near edge, one after it forwards from its far edge, and one
/// over it forwards from its near edge.
fn corners(horizontal: Side, vertical: Side) -> (Anchor, Gravity) {
    let anchor = match (horizontal == Side::After, vertical == Side::After) {
        (false, false) => Anchor::TopLeft,
        (true, false) => Anchor::TopRight,
        (false, true) => Anchor::BottomLeft,
        (true, true) => Anchor::BottomRight,
    };
    let gravity = match (horizontal == Side::Before, vertical == Side::Before) {
        (false, false) => Gravity::BottomRight,
        (true, false) => Gravity::BottomLeft,
        (false, true) => Gravity::TopRight,
        (true, true) => Gravity::TopLeft,
    };
    (anchor, gravity)
}

/// `rect` cut to a parent of `size`, at least 1×1: the anchor rectangle may not extend outside
/// the parent.
fn inside(rect: Rect, size: (u32, u32)) -> Rect {
    let (x, width) = clamp_span(rect.x, rect.width, size.0);
    let (y, height) = clamp_span(rect.y, rect.height, size.1);
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn clamp_span(start: i32, length: u32, limit: u32) -> (i32, u32) {
    let limit = to_i32(limit.max(1));
    let end = start.saturating_add(to_i32(length)).clamp(1, limit);
    let start = start.clamp(0, end.saturating_sub(1));
    (start, end.saturating_sub(start).unsigned_abs())
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: (u32, u32) = (1920, 30);

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_popup_below_its_button_hangs_from_the_bottom_edge() {
        let placement = Placement::new(rect(100, 0, 80, 30), (100, 30), (400, 300), OUTPUT);
        assert_eq!(placement.anchor, Anchor::BottomLeft);
        assert_eq!(placement.gravity, Gravity::BottomRight);
        assert_eq!(placement.offset, (0, 0));
        assert_eq!(placement.anchor_rect, rect(100, 0, 80, 30));
    }

    #[test]
    fn a_popup_above_its_button_grows_upwards_from_the_top_edge() {
        let placement = Placement::new(rect(100, 10, 80, 20), (90, -290), (400, 300), OUTPUT);
        assert_eq!(placement.anchor, Anchor::TopLeft);
        assert_eq!(placement.gravity, Gravity::TopRight);
        assert_eq!(placement.offset, (-10, 0));
    }

    #[test]
    fn a_submenu_beside_its_entry_starts_at_the_far_edge() {
        let placement = Placement::new(rect(0, 40, 200, 30), (204, 36), (150, 90), (200, 300));
        assert_eq!(placement.anchor, Anchor::TopRight);
        assert_eq!(placement.gravity, Gravity::BottomRight);
        assert_eq!(placement.offset, (4, -4));
    }

    #[test]
    fn a_popup_over_its_element_keeps_its_offset_from_the_near_edge() {
        let placement = Placement::new(rect(10, 4, 160, 22), (10, 0), (160, 200), OUTPUT);
        assert_eq!(placement.anchor, Anchor::TopLeft);
        assert_eq!(placement.gravity, Gravity::BottomRight);
        assert_eq!(placement.offset, (0, -4));
    }

    #[test]
    fn the_anchor_stays_inside_the_parent() {
        // an element scrolled half out of a 30 px bar, and one entirely below it
        let placement = Placement::new(rect(-20, 20, 80, 20), (0, 40), (100, 100), OUTPUT);
        assert_eq!(placement.anchor_rect, rect(0, 20, 60, 10));
        assert_eq!(placement.offset, (0, 10));
        let placement = Placement::new(rect(50, 40, 10, 10), (50, 50), (100, 100), OUTPUT);
        assert_eq!(placement.anchor_rect, rect(50, 29, 10, 1));
        assert_eq!(placement.anchor, Anchor::BottomLeft);
        assert_eq!(placement.offset, (0, 20));
    }

    #[test]
    fn a_popup_a_gap_from_its_opener_may_flip() {
        let placement = Placement::new(rect(100, 0, 80, 30), (184, 34), (150, 90), (1920, 300));
        assert!(placement.adjustment().contains(ConstraintAdjustment::FlipX));
        assert!(placement.adjustment().contains(ConstraintAdjustment::FlipY));
    }

    #[test]
    fn a_popup_far_from_its_opener_only_slides() {
        // a tooltip under a module at the bar's end, 700 px from the element holding the popup
        let placement = Placement::new(rect(896, 9, 129, 13), (1759, 30), (179, 48), (1920, 30));
        assert_eq!(placement.offset, (734, 8));
        let adjustment = placement.adjustment();
        assert!(!adjustment.contains(ConstraintAdjustment::FlipX));
        assert!(adjustment.contains(ConstraintAdjustment::FlipY));
        assert!(adjustment.contains(ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY));
    }

    #[test]
    fn sizes_are_at_least_one_pixel() {
        let placement = Placement::new(rect(0, 0, 0, 0), (0, 0), (0, 0), (0, 0));
        assert_eq!(placement.anchor_rect, rect(0, 0, 1, 1));
        assert_eq!(placement.size(), (1, 1));
    }
}
