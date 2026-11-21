use super::{State, place, sctk_layer};
use crate::{
    KeyboardInteractivity,
    strip::{StripSpec, StripSurface},
};
use smithay_client_toolkit::shell::WaylandSurface;
use std::rc::Rc;
use wayland_client::protocol::wl_surface::WlSurface;

impl State {
    pub(super) fn add_strip(&mut self, spec: StripSpec) {
        let StripSpec {
            id,
            config,
            requested,
            on_reveal,
        } = spec;
        let output = config
            .output
            .as_deref()
            .and_then(|name| self.output_named(name));
        let surface = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            surface,
            sctk_layer(config.layer),
            Some(config.namespace.clone()),
            output.as_ref(),
        );
        place(
            &layer,
            &config,
            KeyboardInteractivity::None,
            requested,
            requested,
        );
        layer.commit();
        tracing::debug!(
            namespace = config.namespace,
            ?requested,
            "reveal strip created"
        );
        self.strips
            .push(StripSurface::new(id, layer, requested, on_reveal));
    }

    /// The `on_reveal` of the strip `surface` belongs to, if it is one.
    pub(super) fn strip_revealed_by(&self, surface: &WlSurface) -> Option<Rc<dyn Fn()>> {
        self.strips
            .iter()
            .find(|strip| strip.layer.wl_surface() == surface)
            .map(|strip| Rc::clone(&strip.on_reveal))
    }
}
