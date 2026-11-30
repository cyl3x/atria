use super::{PopupsToClose, Role, State, Surface, inhibitor};
use crate::{
    toplevel::{self, Hints, ToplevelConfig},
    window::LayerWindow,
};
use slint::{
    SharedString,
    platform::{WindowAdapter, WindowEvent},
};
use smithay_client_toolkit::shell::{
    WaylandSurface,
    xdg::window::{Window as XdgWindow, WindowConfigure, WindowHandler},
};
use std::rc::Weak;
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::idle_inhibit::zv1::client::zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1;

/// A window's `xdg_toplevel`. Dropping it destroys the protocol objects and the `wl_surface`.
pub(super) struct ToplevelRole {
    pub(super) window: XdgWindow,
    /// Present while the window keeps the session from going idle.
    pub(super) inhibitor: Option<ZwpIdleInhibitorV1>,
    config: ToplevelConfig,
    /// The title the compositor has; empty until one is sent.
    title: SharedString,
    /// The size hints the compositor has.
    hints: Hints,
}

/// Tells the compositor the title and the size hints `window` has now, where they differ from what
/// it has; whether anything went out, so the caller commits.
pub(super) fn send_toplevel_state(role: &mut ToplevelRole, window: &LayerWindow) -> bool {
    let mut sent = false;
    let title = window.title();
    if role.title != title {
        role.window.set_title(toplevel::bounded(&title));
        role.title = title;
        sent = true;
    }
    let (min, max) = window.limits();
    let hints = toplevel::size_hints(min, max, window.preferred_size(), role.config.floating);
    if role.hints != hints {
        role.window.set_min_size(hints.min);
        role.window.set_max_size(hints.max);
        role.hints = hints;
        sent = true;
    }
    sent
}

impl WindowHandler for State {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &XdgWindow) {
        self.before_slint();
        let Some(window) = self.window_of(window.wl_surface()) else {
            return;
        };
        tracing::debug!("close requested by the compositor");
        window.window().dispatch_event(WindowEvent::CloseRequested);
        // the window's handler let it close: the framework counts it as hidden
        if !window.window().is_visible() {
            self.shared.outputs_changed.set(true);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &XdgWindow,
        configure: WindowConfigure,
        _: u32,
    ) {
        self.configured(
            |surface| surface.is(window.wl_surface()),
            |surface| {
                let ours = surface
                    .window
                    .upgrade()
                    .map_or(surface.size, |window| window.preferred_size());
                tracing::debug!(
                    new_size = ?configure.new_size,
                    tiled = configure.is_tiled(),
                    activated = configure.is_activated(),
                    decoration_mode = ?configure.decoration_mode,
                    "toplevel configure"
                );
                Some(toplevel::configured_size(configure.new_size, ours))
            },
        );
    }
}

impl State {
    /// Shows `window` as an `xdg_toplevel`, with the title and the size hints Slint has now: sway
    /// and Hyprland read them when the window maps, so none of it may wait for the first buffer.
    pub(super) fn show_toplevel(
        &mut self,
        weak: &Weak<LayerWindow>,
        window: &LayerWindow,
        config: ToplevelConfig,
    ) {
        if self.xdg_shell.is_none() {
            tracing::warn!("no xdg_wm_base: a toplevel can't be shown");
            return;
        }
        // the compositor gives a window that maps the keyboard, which a popup's grab would keep
        self.close_popups(&PopupsToClose::Grabbing);
        let Some(xdg_shell) = &self.xdg_shell else {
            return;
        };
        let size = window.preferred_size();
        let size = (size.0.max(1), size.1.max(1));
        let scale = self.first_toplevel_scale();
        let surface = self.compositor.create_surface(&self.qh);
        let (fractional, viewport) = self.scaling(&surface);
        let xdg_window = xdg_shell.create_window(
            surface,
            toplevel::window_decorations(config.decorations),
            &self.qh,
        );
        xdg_window.set_app_id(toplevel::bounded(&config.app_id));
        let inhibitor = if window.idle_inhibit() {
            inhibitor(
                self.idle_inhibit.as_ref(),
                xdg_window.wl_surface(),
                &self.qh,
            )
        } else {
            None
        };
        let mut role = ToplevelRole {
            window: xdg_window,
            inhibitor,
            config,
            title: SharedString::new(),
            hints: Hints::default(),
        };
        send_toplevel_state(&mut role, window);
        role.window.commit();
        tracing::debug!(
            app_id = role.config.app_id,
            floating = role.config.floating,
            ?size,
            "toplevel created"
        );
        self.surfaces.push(Surface {
            window: Weak::clone(weak),
            role: Role::Toplevel(role),
            fractional,
            viewport,
            size,
            scale,
            configured: false,
            frame_pending: false,
            entered: Vec::new(),
            followed: None,
            blur: None,
        });
        self.update_blur(weak);
    }

    /// Moves a shown toplevel to the app id, decoration mode and floating it has now.
    pub(super) fn reconfigure_toplevel(
        &mut self,
        weak: &Weak<LayerWindow>,
        window: &LayerWindow,
        config: ToplevelConfig,
    ) {
        let Some(Surface {
            role: Role::Toplevel(role),
            ..
        }) = self.surfaces.iter_mut().find(|surface| surface.shows(weak))
        else {
            return;
        };
        if config == role.config {
            return;
        }
        if config.app_id != role.config.app_id {
            role.window.set_app_id(toplevel::bounded(&config.app_id));
        }
        if config.decorations != role.config.decorations {
            role.window
                .request_decoration_mode(Some(toplevel::decoration_mode(config.decorations)));
        }
        role.config = config;
        send_toplevel_state(role, window);
        role.window.commit();
        tracing::debug!(app_id = role.config.app_id, "toplevel moved");
    }
}
