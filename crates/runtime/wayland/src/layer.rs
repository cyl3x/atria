//! How a window's layer surface is placed: the layer, the edges it's anchored to and its distance
//! from them, the space it reserves, keyboard focus, and the output; and the rectangles on it that
//! take pointer input.

/// The layer-shell layer a surface lives on, from bottom to top.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layer {
    /// Below everything, like a wallpaper.
    Background,
    /// Below windows.
    Bottom,
    /// Above windows, below fullscreen windows: bars.
    #[default]
    Top,
    /// Above everything, fullscreen windows included: switcher, OSD.
    Overlay,
}

/// The output edges a surface is anchored to. Anchored to two opposite edges, it stretches
/// between them; anchored to none on an axis, it's centred on that axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one independent flag per edge, as the protocol has them"
)]
pub struct Anchor {
    /// Anchored to the top edge.
    pub top: bool,
    /// Anchored to the bottom edge.
    pub bottom: bool,
    /// Anchored to the left edge.
    pub left: bool,
    /// Anchored to the right edge.
    pub right: bool,
}

/// An edge of an output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    /// The top edge.
    Top,
    /// The bottom edge.
    Bottom,
    /// The left edge.
    Left,
    /// The right edge.
    Right,
}

impl Edge {
    /// Whether the edge runs left to right.
    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
}

impl Anchor {
    /// The edge a surface with this anchor sits on: the one anchored edge whose opposite isn't
    /// anchored too. `None` for a surface anchored to none, to two opposite edges only, or to
    /// a corner, where two edges qualify.
    #[must_use]
    pub fn edge(self) -> Option<Edge> {
        let edges = [
            (Edge::Top, self.top && !self.bottom),
            (Edge::Bottom, self.bottom && !self.top),
            (Edge::Left, self.left && !self.right),
            (Edge::Right, self.right && !self.left),
        ];
        let mut found = edges
            .into_iter()
            .filter_map(|(edge, sits)| sits.then_some(edge));
        let edge = found.next()?;
        found.next().is_none().then_some(edge)
    }

    fn stretches_horizontally(self) -> bool {
        self.left && self.right
    }

    fn stretches_vertically(self) -> bool {
        self.top && self.bottom
    }

    /// The size to request for content of `preferred` size: 0 on an axis where the surface
    /// stretches, so the compositor decides.
    pub(crate) fn requested_size(self, preferred: (u32, u32)) -> (u32, u32) {
        (
            if self.stretches_horizontally() {
                0
            } else {
                preferred.0.max(1)
            },
            if self.stretches_vertically() {
                0
            } else {
                preferred.1.max(1)
            },
        )
    }

    /// The size along the axis away from the one edge the surface sits on, or `None` when that
    /// edge is ambiguous (no edge, a corner, or stretched on both axes).
    fn depth(self, size: (u32, u32)) -> Option<u32> {
        let horizontal_edge = self.top != self.bottom;
        let vertical_edge = self.left != self.right;
        match (horizontal_edge, vertical_edge) {
            (true, false) => Some(size.1),
            (false, true) => Some(size.0),
            _ => None,
        }
    }
}

/// The distance of a surface from the output edges it's anchored to, in logical pixels; the
/// margin of an edge it isn't anchored to has no effect. Compositors add the margin of the edge a
/// surface reserves space along to its exclusive zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Margins {
    /// From the top edge.
    pub top: i32,
    /// From the right edge.
    pub right: i32,
    /// From the bottom edge.
    pub bottom: i32,
    /// From the left edge.
    pub left: i32,
}

/// The space a surface keeps other surfaces and windows out of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExclusiveZone {
    /// Reserve nothing, and stay clear of what others reserve.
    #[default]
    Respect,
    /// Reserve nothing, and extend under what others reserve.
    Ignore,
    /// Reserve the surface's own depth along the edge it's anchored to, as bars do; nothing when
    /// that edge is ambiguous.
    Auto,
    /// Reserve this many logical pixels along the edge it's anchored to, whatever its size;
    /// nothing when that edge is ambiguous.
    Reserve(u32),
}

impl ExclusiveZone {
    /// The protocol value for a surface of `size` (logical) with `anchor`: -1 for
    /// [`Ignore`](Self::Ignore), 0 for [`Respect`](Self::Respect), the zone for
    /// [`Reserve`](Self::Reserve), and for [`Auto`](Self::Auto) the depth along the anchored edge,
    /// 0 where that edge is ambiguous.
    #[must_use]
    pub fn value(self, anchor: Anchor, size: (u32, u32)) -> i32 {
        match self {
            Self::Respect => 0,
            Self::Ignore => -1,
            Self::Auto => anchor.depth(size).map_or(0, crate::scale::to_i32),
            // the compositor ignores it on an ambiguous edge
            Self::Reserve(zone) => crate::scale::to_i32(zone),
        }
    }
}

/// Which keyboard input a surface takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KeyboardInteractivity {
    /// No keyboard input.
    #[default]
    None,
    /// All keyboard input while shown, as a switcher needs.
    Exclusive,
    /// Keyboard input when the user focuses it, like a window.
    OnDemand,
}

/// Where and how a window's layer surface appears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerConfig {
    /// The namespace compositors match rules against, such as `atria-bar`.
    pub namespace: String,
    /// The layer.
    pub layer: Layer,
    /// The edges it's anchored to.
    pub anchor: Anchor,
    /// Its distance from them.
    pub margins: Margins,
    /// The space it reserves.
    pub exclusive_zone: ExclusiveZone,
    /// Its keyboard input.
    pub keyboard: KeyboardInteractivity,
    /// The output's name (`DP-1`, `eDP-1`); `None`, or a name no output has, lets the compositor
    /// choose.
    pub output: Option<String>,
}

impl Default for LayerConfig {
    fn default() -> Self {
        Self {
            namespace: "atria".into(),
            layer: Layer::default(),
            anchor: Anchor::default(),
            margins: Margins::default(),
            exclusive_zone: ExclusiveZone::default(),
            keyboard: KeyboardInteractivity::default(),
            output: None,
        }
    }
}

/// A rectangle on a surface, in logical pixels from its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    /// From the left edge.
    pub x: i32,
    /// From the top edge.
    pub y: i32,
    /// Its width.
    pub width: u32,
    /// Its height.
    pub height: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOP_BAR: Anchor = Anchor {
        top: true,
        bottom: false,
        left: true,
        right: true,
    };

    #[test]
    fn the_edge_is_the_one_anchored_side_without_an_anchored_opposite() {
        let anchor = |top, bottom, left, right| Anchor {
            top,
            bottom,
            left,
            right,
        };
        assert_eq!(TOP_BAR.edge(), Some(Edge::Top));
        assert_eq!(anchor(false, true, true, true).edge(), Some(Edge::Bottom));
        assert_eq!(anchor(false, true, false, false).edge(), Some(Edge::Bottom));
        assert_eq!(anchor(true, true, true, false).edge(), Some(Edge::Left));
        assert_eq!(anchor(true, true, false, true).edge(), Some(Edge::Right));
        // two opposite sides, none, and a corner have no edge
        assert_eq!(anchor(true, true, false, false).edge(), None);
        assert_eq!(anchor(true, true, true, true).edge(), None);
        assert_eq!(Anchor::default().edge(), None);
        assert_eq!(anchor(true, false, true, false).edge(), None);
    }

    #[test]
    fn stretched_axes_leave_the_size_to_the_compositor() {
        assert_eq!(TOP_BAR.requested_size((800, 24)), (0, 24));
        let centred = Anchor::default();
        assert_eq!(centred.requested_size((300, 200)), (300, 200));
        assert_eq!(centred.requested_size((0, 0)), (1, 1));
    }

    #[test]
    fn auto_zone_reserves_the_depth_along_the_anchored_edge() {
        assert_eq!(ExclusiveZone::Auto.value(TOP_BAR, (1920, 24)), 24);
        let left_dock = Anchor {
            top: true,
            bottom: true,
            left: true,
            right: false,
        };
        assert_eq!(ExclusiveZone::Auto.value(left_dock, (48, 1080)), 48);
        let corner = Anchor {
            top: true,
            bottom: false,
            left: false,
            right: true,
        };
        assert_eq!(ExclusiveZone::Auto.value(corner, (300, 200)), 0);
        assert_eq!(ExclusiveZone::Auto.value(Anchor::default(), (300, 200)), 0);
    }

    #[test]
    fn fixed_zones_ignore_the_size() {
        assert_eq!(ExclusiveZone::Respect.value(TOP_BAR, (1920, 24)), 0);
        assert_eq!(ExclusiveZone::Ignore.value(TOP_BAR, (1920, 24)), -1);
        assert_eq!(ExclusiveZone::Reserve(40).value(TOP_BAR, (1920, 24)), 40);
        assert_eq!(
            ExclusiveZone::Reserve(u32::MAX).value(TOP_BAR, (1920, 24)),
            i32::MAX
        );
    }
}
