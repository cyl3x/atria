use super::{PopupsToClose, Role, State, Surface, inhibitor};
use crate::{
    Anchor, KeyboardInteractivity, Layer, LayerConfig, Margins, scale::valid_scale,
    window::LayerWindow,
};
use slint::platform::WindowAdapter;
use smithay_client_toolkit::shell::{
    WaylandSurface,
    wlr_layer::{self, LayerShellHandler, LayerSurface, LayerSurfaceConfigure, SurfaceKind},
};
use std::{cell::Cell, rc::Weak, time::Instant};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    protocol::wl_callback::{self, WlCallback},
};
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;

pub(super) struct LayerRole {
    pub(super) layer: LayerSurface,
    /// Present while the window keeps the session from going idle.
    pub(super) inhibitor: Option<ZwpIdleInhibitorV1>,
    /// The placement the surface has.
    pub(super) config: LayerConfig,
    /// The logical size last asked for; 0 on axes where the surface stretches.
    pub(super) requested: (u32, u32),
    /// Until when a configure for `requested` is waited for: the window draws at the size it has
    /// after that, or at the configure's.
    pub(super) resize_until: Option<Instant>,
    /// Whether a tapped text field has the keyboard placed exclusive (`touch_keyboard_wanted`).
    pub(super) touch_keyboard: bool,
    /// Whether a popup that grabs is open over the surface (`place_popup_keyboards`).
    pub(super) popup_keyboard: bool,
    /// The exclusive zone last sent to the compositor.
    pub(super) zone: Cell<i32>,
}

impl LayerRole {
    /// The keyboard interactivity the surface has now.
    pub(super) fn keyboard(&self, locking: bool) -> KeyboardInteractivity {
        keyboard_placed(
            locking,
            &self.config,
            self.touch_keyboard,
            self.popup_keyboard,
        )
    }

    /// Whether the compositor lets the surface move to another layer (`set_layer`, version 2).
    pub(super) fn changes_layer(&self) -> bool {
        let SurfaceKind::Wlr(wlr) = self.layer.kind() else {
            return false;
        };
        wlr.version() >= 2
    }
}

/// The keyboard interactivity a layer surface with `config` has while the session is `locking`
/// (held or being taken): none, so the compositor gives the keyboard to lock surfaces only (sway
/// 1.12 hands a layer surface that maps the focus whatever client holds the lock).
pub(super) fn keyboard_while(locking: bool, config: &LayerConfig) -> KeyboardInteractivity {
    if locking {
        KeyboardInteractivity::None
    } else {
        config.keyboard
    }
}

/// `keyboard_while`, but exclusive while a tapped text field holds the keyboard
/// (`touch::touch_keyboard_wanted`) or a popup that grabs is open over the surface.
pub(super) fn keyboard_placed(
    locking: bool,
    config: &LayerConfig,
    touch_keyboard: bool,
    popup_keyboard: bool,
) -> KeyboardInteractivity {
    if (touch_keyboard || popup_keyboard) && !locking {
        KeyboardInteractivity::Exclusive
    } else {
        keyboard_while(locking, config)
    }
}

/// Whether a surface moving from `before` to `after` takes all keyboard input only now.
pub(super) fn turns_exclusive(locking: bool, before: &LayerConfig, after: &LayerConfig) -> bool {
    keyboard_while(locking, after) == KeyboardInteractivity::Exclusive
        && keyboard_while(locking, before) != KeyboardInteractivity::Exclusive
}

/// Writes `config`'s placement but the layer and the keyboard interactivity (`keyboard` stands in
/// for it) to a layer surface, for content of `requested` size that has `size` now; the caller
/// commits.
pub(super) fn place(
    layer: &LayerSurface,
    config: &LayerConfig,
    keyboard: KeyboardInteractivity,
    requested: (u32, u32),
    size: (u32, u32),
) {
    let Margins {
        top,
        right,
        bottom,
        left,
    } = config.margins;
    layer.set_anchor(sctk_anchor(config.anchor));
    layer.set_margin(top, right, bottom, left);
    layer.set_keyboard_interactivity(sctk_keyboard(keyboard));
    layer.set_exclusive_zone(config.exclusive_zone.value(config.anchor, size));
    layer.set_size(requested.0, requested.1);
}

pub(super) fn sctk_layer(layer: Layer) -> wlr_layer::Layer {
    match layer {
        Layer::Background => wlr_layer::Layer::Background,
        Layer::Bottom => wlr_layer::Layer::Bottom,
        Layer::Top => wlr_layer::Layer::Top,
        Layer::Overlay => wlr_layer::Layer::Overlay,
    }
}

fn sctk_anchor(anchor: Anchor) -> wlr_layer::Anchor {
    let edges = [
        (anchor.top, wlr_layer::Anchor::TOP),
        (anchor.bottom, wlr_layer::Anchor::BOTTOM),
        (anchor.left, wlr_layer::Anchor::LEFT),
        (anchor.right, wlr_layer::Anchor::RIGHT),
    ];
    edges
        .into_iter()
        .filter(|&(anchored, _)| anchored)
        .fold(wlr_layer::Anchor::empty(), |all, (_, edge)| all | edge)
}

pub(super) fn sctk_keyboard(keyboard: KeyboardInteractivity) -> wlr_layer::KeyboardInteractivity {
    match keyboard {
        KeyboardInteractivity::None => wlr_layer::KeyboardInteractivity::None,
        KeyboardInteractivity::Exclusive => wlr_layer::KeyboardInteractivity::Exclusive,
        KeyboardInteractivity::OnDemand => wlr_layer::KeyboardInteractivity::OnDemand,
    }
}

impl LayerShellHandler for State {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.before_slint();
        // the framework makes the strip again with the window's other surfaces, after the outputs
        // changed
        if self
            .strips
            .iter()
            .any(|strip| strip.layer.wl_surface() == layer.wl_surface())
        {
            self.strips
                .retain(|strip| strip.layer.wl_surface() != layer.wl_surface());
            self.shared.outputs_changed.set(true);
            return;
        }
        let Some(surface) = self
            .surfaces
            .iter()
            .find(|surface| surface.is(layer.wl_surface()))
        else {
            return;
        };
        let window = Weak::clone(&surface.window);
        tracing::debug!("layer surface closed by the compositor");
        self.hide(&window);
        // the framework shows it again elsewhere, or counts it as hidden
        self.shared.outputs_changed.set(true);
        if let Some(window) = window.upgrade()
            && let Err(error) = window.window().hide()
        {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "hiding a closed window"
            );
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        if let Some(strip) = self
            .strips
            .iter_mut()
            .find(|strip| strip.layer.wl_surface() == layer.wl_surface())
        {
            let size = (
                if configure.new_size.0 > 0 {
                    configure.new_size.0
                } else {
                    strip.requested.0.max(1)
                },
                if configure.new_size.1 > 0 {
                    configure.new_size.1
                } else {
                    strip.requested.1.max(1)
                },
            );
            if let Err(error) = strip.draw(&self.shm, size) {
                tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "drawing a reveal strip"
                );
            }
            return;
        }
        self.configured(
            |surface| surface.is(layer.wl_surface()),
            |surface| {
                let Role::Layer(role) = &surface.role else {
                    return None;
                };
                // 0 leaves the size to the client
                let pick =
                    |given: u32, requested: u32| if given > 0 { given } else { requested.max(1) };
                Some((
                    pick(configure.new_size.0, role.requested.0),
                    pick(configure.new_size.1, role.requested.1),
                ))
            },
        );
    }
}

/// The roundtrip after a layer surface's exclusive zone changed.
#[derive(Debug)]
struct ZoneApplied;

impl Dispatch<WlCallback, ZoneApplied> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &ZoneApplied,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.shared.zones_applied.set(true);
        }
    }
}

impl State {
    pub(super) fn show_layer(&mut self, weak: &Weak<LayerWindow>, window: &LayerWindow) {
        let config = window.config();
        let output = config
            .output
            .as_deref()
            .and_then(|name| self.output_named(name));
        if let (Some(name), None) = (&config.output, &output) {
            tracing::warn!(
                output = name,
                namespace = config.namespace,
                "no such output, the compositor chooses one"
            );
        }
        // the output's integer scale until the compositor says more: no blurry first frame
        let scale = output
            .as_ref()
            .and_then(|output| self.outputs.info(output))
            .and_then(|info| valid_scale(f64::from(info.scale_factor)))
            .unwrap_or(1.0);
        let requested = config.anchor.requested_size(window.preferred_size());

        let surface = self.compositor.create_surface(&self.qh);
        let (fractional, viewport) = self.scaling(&surface);
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            surface,
            sctk_layer(config.layer),
            Some(config.namespace.clone()),
            output.as_ref(),
        );
        let keyboard = keyboard_while(self.locking(), &config);
        if keyboard == KeyboardInteractivity::Exclusive {
            // a popup's grab would keep the keys from the window that asks for all of them
            self.close_popups(&PopupsToClose::Grabbing);
        }
        place(&layer, &config, keyboard, requested, requested);
        self.set_input_region(layer.wl_surface(), window.input_region().as_deref());
        let inhibitor = if window.idle_inhibit() {
            inhibitor(self.idle_inhibit.as_ref(), layer.wl_surface(), &self.qh)
        } else {
            None
        };
        layer.commit();
        tracing::debug!(
            namespace = config.namespace,
            ?requested,
            "layer surface created"
        );
        self.surfaces.push(Surface {
            window: Weak::clone(weak),
            role: Role::Layer(LayerRole {
                layer,
                inhibitor,
                config,
                requested,
                resize_until: None,
                touch_keyboard: false,
                popup_keyboard: false,
                zone: Cell::new(0),
            }),
            fractional,
            viewport,
            size: requested,
            scale,
            configured: false,
            frame_pending: false,
            entered: Vec::new(),
            followed: None,
            blur: None,
        });
        self.update_blur(weak);
    }

    /// Asks the compositor to answer once it has processed what was sent so far, when a zone
    /// changed: the answer says the zone is in effect (`ZoneApplied`).
    pub(super) fn sync_zones(&mut self) {
        if self.shared.zone_sync.replace(false) {
            self.conn.display().sync(&self.qh, ZoneApplied);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_layer_surface_takes_no_keyboard_while_the_session_is_locked() {
        for keyboard in [
            KeyboardInteractivity::None,
            KeyboardInteractivity::Exclusive,
            KeyboardInteractivity::OnDemand,
        ] {
            let config = LayerConfig {
                keyboard,
                ..LayerConfig::default()
            };

            assert_eq!(keyboard_while(true, &config), KeyboardInteractivity::None);
            assert_eq!(keyboard_while(false, &config), keyboard);
        }
    }

    #[test]
    fn a_surface_turns_exclusive_only_when_it_wasnt_and_the_session_isnt_locked() {
        let with = |keyboard| LayerConfig {
            keyboard,
            ..LayerConfig::default()
        };
        let none = with(KeyboardInteractivity::None);
        let exclusive = with(KeyboardInteractivity::Exclusive);
        assert!(turns_exclusive(false, &none, &exclusive));
        assert!(!turns_exclusive(false, &exclusive, &exclusive));
        assert!(!turns_exclusive(false, &exclusive, &none));
        assert!(
            !turns_exclusive(true, &none, &exclusive),
            "none while locked"
        );
    }

    #[test]
    fn a_tapped_field_places_the_keyboard_exclusive_until_it_lets_go() {
        let on_demand = LayerConfig {
            keyboard: KeyboardInteractivity::OnDemand,
            ..LayerConfig::default()
        };
        assert_eq!(
            keyboard_placed(false, &on_demand, true, false),
            KeyboardInteractivity::Exclusive
        );
        assert_eq!(
            keyboard_placed(false, &on_demand, false, false),
            KeyboardInteractivity::OnDemand
        );
        assert_eq!(
            keyboard_placed(true, &on_demand, true, false),
            KeyboardInteractivity::None,
            "locked"
        );
    }

    #[test]
    fn an_open_popup_makes_the_surface_exclusive_whatever_config_and_touch_ask() {
        let with = |keyboard| LayerConfig {
            keyboard,
            ..LayerConfig::default()
        };
        for keyboard in [
            KeyboardInteractivity::None,
            KeyboardInteractivity::OnDemand,
            KeyboardInteractivity::Exclusive,
        ] {
            let config = with(keyboard);
            for touch in [false, true] {
                assert_eq!(
                    keyboard_placed(false, &config, touch, true),
                    KeyboardInteractivity::Exclusive,
                    "{keyboard:?}, touch {touch}"
                );
                assert_eq!(
                    keyboard_placed(true, &config, touch, true),
                    KeyboardInteractivity::None,
                    "locked, {keyboard:?}"
                );
            }
            assert_eq!(keyboard_placed(false, &config, false, false), keyboard);
        }
    }
}
