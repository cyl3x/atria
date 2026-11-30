//! Reveal strips: the thin transparent layer surfaces that sense the pointer at the edge of a
//! window that is hidden (`LayerWindow.reveal-edge`).
//!
//! The strip has the window's layer, anchors and output, and sits on the output's edge, where a
//! pointer pushed against it stops: the window's margin from that edge is left out, its margins
//! along the edge are kept. It has a thickness along the axis away from the edge and the window's
//! extent along it, takes the pointer and touch (never the keyboard) and draws nothing: one
//! transparent `wl_shm` buffer of its own size, made once the compositor has said what that is. It
//! costs no frames and no timers.

use std::rc::Rc;

use smithay_client_toolkit::{
    shell::{WaylandSurface, wlr_layer::LayerSurface},
    shm::{
        Shm,
        slot::{Buffer, SlotPool},
    },
};
use wayland_client::protocol::wl_shm::Format;

use crate::{
    Anchor, Edge, ExclusiveZone, KeyboardInteractivity, LayerConfig, platform::Shared,
    scale::to_i32,
};

/// What a strip is, as a request to the event loop.
pub(crate) struct StripSpec {
    pub(crate) id: u64,
    pub(crate) config: LayerConfig,
    /// The size to request: 0 on an axis where the strip stretches.
    pub(crate) requested: (u32, u32),
    pub(crate) on_reveal: Rc<dyn Fn()>,
}

/// A strip's surface, while it exists.
pub(crate) struct StripSurface {
    pub(crate) id: u64,
    pub(crate) layer: LayerSurface,
    pub(crate) requested: (u32, u32),
    pub(crate) on_reveal: Rc<dyn Fn()>,
    /// The buffer and the pool it lives in, once the compositor has configured the surface.
    buffer: Option<(SlotPool, Buffer)>,
}

impl StripSurface {
    pub(crate) fn new(
        id: u64,
        layer: LayerSurface,
        requested: (u32, u32),
        on_reveal: Rc<dyn Fn()>,
    ) -> Self {
        Self {
            id,
            layer,
            requested,
            on_reveal,
            buffer: None,
        }
    }

    /// Attaches a transparent buffer of `size` and commits, replacing the one it has.
    pub(crate) fn draw(&mut self, shm: &Shm, size: (u32, u32)) -> Result<(), crate::Error> {
        let (width, height) = (to_i32(size.0), to_i32(size.1));
        let stride = width.saturating_mul(4);
        let bytes = (size.0 as usize)
            .saturating_mul(size.1 as usize)
            .saturating_mul(4);
        let mut pool = SlotPool::new(bytes, shm).map_err(crate::Error::shm)?;
        // a new pool is zeroed: every pixel transparent
        let (buffer, _) = pool
            .create_buffer(width, height, stride, Format::Argb8888)
            .map_err(crate::Error::shm)?;
        let surface = self.layer.wl_surface();
        buffer.attach_to(surface).map_err(crate::Error::shm)?;
        surface.damage_buffer(0, 0, width, height);
        surface.commit();
        self.buffer = Some((pool, buffer));
        Ok(())
    }
}

/// The layer surface config of the strip on `edge` of a window placed by `window`: the same layer,
/// anchors and output, no margin from the edge, nothing reserved and no keyboard.
pub(crate) fn strip_config(window: &LayerConfig, edge: Edge) -> LayerConfig {
    let mut margins = window.margins;
    match edge {
        Edge::Top => margins.top = 0,
        Edge::Bottom => margins.bottom = 0,
        Edge::Left => margins.left = 0,
        Edge::Right => margins.right = 0,
    }
    LayerConfig {
        namespace: format!("{}-reveal", window.namespace),
        exclusive_zone: match window.exclusive_zone {
            ExclusiveZone::Ignore => ExclusiveZone::Ignore,
            ExclusiveZone::Respect | ExclusiveZone::Auto | ExclusiveZone::Reserve(_) => {
                ExclusiveZone::Respect
            }
        },
        keyboard: KeyboardInteractivity::None,
        margins,
        ..window.clone()
    }
}

/// The size to request for a strip on `edge` of `anchor`: `thickness` away from the edge and
/// `extent` along it, 0 along it where the anchors stretch it.
pub(crate) fn strip_size(anchor: Anchor, edge: Edge, extent: u32, thickness: u32) -> (u32, u32) {
    let thickness = thickness.max(1);
    let preferred = if edge.is_horizontal() {
        (extent, thickness)
    } else {
        (thickness, extent)
    };
    anchor.requested_size(preferred)
}

/// A strip while it exists: dropping it queues the removal of its surface, which the event loop
/// carries out. UI thread only.
#[must_use = "the strip goes when this is dropped"]
pub struct RevealStrip {
    pub(crate) id: u64,
    pub(crate) shared: Rc<Shared>,
}

impl std::fmt::Debug for RevealStrip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevealStrip")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Drop for RevealStrip {
    fn drop(&mut self) {
        self.shared
            .requests
            .borrow_mut()
            .push(crate::window::Request::RemoveStrip(self.id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Margins;

    const BOTTOM_BAR: Anchor = Anchor {
        top: false,
        bottom: true,
        left: true,
        right: true,
    };

    #[test]
    fn a_stretched_strip_leaves_its_length_to_the_compositor() {
        assert_eq!(strip_size(BOTTOM_BAR, Edge::Bottom, 300, 2), (0, 2));
    }

    #[test]
    fn a_strip_is_as_long_as_the_window_where_the_anchors_leave_it() {
        let bottom = Anchor {
            bottom: true,
            ..Anchor::default()
        };
        assert_eq!(strip_size(bottom, Edge::Bottom, 300, 2), (300, 2));
        let left = Anchor {
            top: true,
            bottom: true,
            left: true,
            right: false,
        };
        assert_eq!(strip_size(left, Edge::Left, 300, 3), (3, 0));
    }

    #[test]
    fn the_strip_reserves_nothing_and_takes_no_keys() {
        let window = LayerConfig {
            namespace: "dock".into(),
            exclusive_zone: ExclusiveZone::Reserve(40),
            keyboard: KeyboardInteractivity::Exclusive,
            ..LayerConfig::default()
        };
        let strip = strip_config(&window, Edge::Bottom);
        assert_eq!(strip.namespace, "dock-reveal");
        assert_eq!(strip.exclusive_zone, ExclusiveZone::Respect);
        assert_eq!(strip.keyboard, KeyboardInteractivity::None);
    }

    #[test]
    fn the_strip_sits_on_the_output_edge_and_keeps_the_margins_along_it() {
        let dock = LayerConfig {
            anchor: Anchor {
                bottom: true,
                ..Anchor::default()
            },
            margins: Margins {
                top: 3,
                right: 2,
                bottom: 8,
                left: 4,
            },
            ..LayerConfig::default()
        };
        let strip = strip_config(&dock, Edge::Bottom);
        assert_eq!(
            strip.margins,
            Margins {
                top: 3,
                right: 2,
                bottom: 0,
                left: 4,
            }
        );
        assert_eq!(strip_config(&dock, Edge::Left).margins.left, 0);
        assert_eq!(strip_config(&dock, Edge::Left).margins.bottom, 8);
    }
}
