use super::{NoEvents, State};
use crate::scale::valid_scale;
use smithay_client_toolkit::{compositor::CompositorHandler, dispatch2::Dispatch2};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{
        wl_output::{Transform, WlOutput},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::wp_fractional_scale_v1::{self, WpFractionalScaleV1},
    viewporter::client::wp_viewport::WpViewport,
};

impl CompositorHandler for State {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &WlSurface,
        factor: i32,
    ) {
        self.before_slint();
        // the integer fallback; with fractional scaling, its preferred scale decides
        if self.fractional.is_some() {
            return;
        }
        if let Some(scale) = valid_scale(f64::from(factor)) {
            self.set_scale(surface, scale);
        } else {
            tracing::warn!(factor, "ignoring the compositor's buffer scale");
        }
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, wl_surface: &WlSurface, _: u32) {
        self.clock.frame_callback();
        let Some(surface) = self
            .surfaces
            .iter_mut()
            .find(|surface| surface.is(wl_surface))
        else {
            return;
        };
        surface.frame_pending = false;
        // without wp_presentation, the callback of a followed frame says it was shown
        if let Some(frame) = surface.followed.take() {
            self.frame_presented(wl_surface, frame);
        }
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        wl_surface: &WlSurface,
        output: &WlOutput,
    ) {
        if let Some(surface) = self.surfaces.iter_mut().find(|s| s.is(wl_surface)) {
            surface.entered.retain(|entered| entered != output);
            surface.entered.push(output.clone());
            if !surface.mapped {
                surface.mapped = true;
                if let Some(window) = surface.window.upgrade() {
                    surface.sync_inhibitor(window.idle_inhibit(), self.idle_inhibit.as_ref(), qh);
                }
            }
            self.tell_outputs();
        }
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        wl_surface: &WlSurface,
        output: &WlOutput,
    ) {
        if let Some(surface) = self.surfaces.iter_mut().find(|s| s.is(wl_surface)) {
            surface.entered.retain(|entered| entered != output);
            self.tell_outputs();
        }
    }
}

/// User data of a surface's `wp_fractional_scale_v1`.
pub(crate) struct ScaleData;

impl Dispatch2<WpFractionalScaleV1, State> for ScaleData {
    fn event(
        &self,
        state: &mut State,
        proxy: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale: in_120ths } = event {
            state.before_slint();
            let Some(scale) = valid_scale(f64::from(in_120ths) / 120.0) else {
                tracing::warn!(in_120ths, "ignoring the compositor's preferred scale");
                return;
            };
            if let Some(wl_surface) = state
                .surfaces
                .iter()
                .find(|surface| surface.fractional.as_ref() == Some(proxy))
                .map(|surface| surface.wl_surface().clone())
            {
                state.set_scale(&wl_surface, scale);
            }
        }
    }
}

impl State {
    /// The scale a toplevel's first frame is drawn at, the largest of the outputs' (at least 1):
    /// the compositor tells a window's scale only after it maps, and not which output it maps on.
    pub(super) fn first_toplevel_scale(&self) -> f64 {
        self.shared
            .outputs
            .borrow()
            .iter()
            .filter_map(|output| valid_scale(output.scale))
            .fold(1.0, f64::max)
    }

    /// The fractional scale and the viewport of a new surface, where the compositor has both.
    pub(super) fn scaling(
        &self,
        surface: &WlSurface,
    ) -> (Option<WpFractionalScaleV1>, Option<WpViewport>) {
        self.fractional
            .as_ref()
            .map(|(manager, viewporter)| {
                (
                    manager.get_fractional_scale(surface, &self.qh, ScaleData),
                    // a viewport sends no event the platform reads
                    viewporter.get_viewport(surface, &self.qh, NoEvents),
                )
            })
            .unzip()
    }

    fn set_scale(&mut self, wl_surface: &WlSurface, scale: f64) {
        let Some(surface) = self
            .surfaces
            .iter_mut()
            .find(|surface| surface.is(wl_surface))
        else {
            return;
        };
        if (surface.scale - scale).abs() < f64::EPSILON {
            return;
        }
        surface.scale = scale;
        if surface.configured
            && let Some(window) = surface.window.upgrade()
            && surface.apply_geometry(&window)
        {
            self.shared.zone_sync.set(true);
        }
    }
}
