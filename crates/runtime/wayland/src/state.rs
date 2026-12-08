//! The Wayland side: globals, a layer surface or an `xdg_toplevel` per shown window and an
//! `xdg_popup` per shown popup, scaling, and input routed to the window it belongs to.
//!
//! The xdg globals are sctk's `XdgShell`, which also binds `zxdg_decoration_manager_v1` (a toplevel
//! asks who draws its frame; a popup needs nothing of it) and `xdg_wm_dialog_v1`, which nothing
//! here uses: sway doesn't implement it, and Hyprland's use needs a parent toplevel that a shell
//! has none to give.
//!
//! Scaling uses `wp_fractional_scale_v1` with `wp_viewporter` when the compositor has both: the
//! buffer is `round(logical × scale)` and the viewport presents it at the logical size. Without
//! them, the integer buffer scale of the outputs the surface is on.

mod activation;
mod compositor;
mod data;
mod drag_out;
pub(crate) mod drag_source;
mod drop_payload;
mod incoming;
mod keyboard;
mod layers;
mod lock;
mod outgoing;
mod outputs;
mod pointer;
mod popups;
mod seat;
mod strips;
mod toplevels;
mod touches;

use activation::{PendingToken, Press};
use keyboard::{KeyboardBack, WindowRef, tell};
use layers::{LayerRole, keyboard_placed, place, sctk_keyboard, sctk_layer, turns_exclusive};
use lock::{LockRetry, LockRole, input_barred, lock_retry_delay};
use pointer::SeatPointer;
use popups::{PopupRole, PopupStart, PopupsToClose};
use std::{
    mem,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use toplevels::{ToplevelRole, send_toplevel_state};

use i_slint_core::animations::{AnimationDriver, CURRENT_ANIMATION_DRIVER};
use slint::{
    LogicalSize, PhysicalSize, SharedString,
    platform::{WindowAdapter, WindowEvent},
};
use smithay_client_toolkit::{
    compositor::{CompositorState, FrameCallbackData, Region},
    data_device_manager::DataDeviceManagerState,
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    output::OutputState,
    reexports::calloop::LoopHandle,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{SeatState, pointer::cursor_shape::CursorShapeManager},
    session_lock::{SessionLock, SessionLockState},
    shell::{
        WaylandSurface,
        wlr_layer::LayerShell,
        xdg::{XdgShell, popup::Popup as PopupSurface},
    },
    shm::{Shm, ShmHandler},
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::GlobalList,
    protocol::{
        wl_keyboard::WlKeyboard, wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface,
        wl_touch::WlTouch,
    },
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::{Capability, ExtBackgroundEffectManagerV1},
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};
use wayland_protocols::wp::{
    fractional_scale::v1::client::{
        wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
        wp_fractional_scale_v1::WpFractionalScaleV1,
    },
    idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
        zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
    },
    presentation_time::client::wp_presentation::WpPresentation,
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols_wlr::output_power_management::v1::client::zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1;

use crate::{
    BlurRegion, Error, KeyboardInteractivity, Rect,
    clipboard::Clipboard,
    clock::{self, Clock},
    keys::{Focus, LockKeyboard},
    platform::Shared,
    popup::{self},
    power::Entry,
    presentation::Followed,
    repeat::{KeyRepeat, RepeatingKeys},
    scale::{narrow, rendered_logical, round_u32, to_i32, to_physical},
    strip::StripSurface,
    touch::Touches,
    touch_typing::TouchTyping,
    transfer::Transfers,
    window::{self, Committed, LayerWindow, Request},
};

/// How long a layer surface waits for the configure that answers its new size, which only a
/// compositor that doesn't send one makes pass.
const CONFIGURE_WAIT: Duration = Duration::from_millis(200);

/// The Wayland part of a shown window.
struct Surface {
    window: Weak<LayerWindow>,
    role: Role,
    fractional: Option<WpFractionalScaleV1>,
    viewport: Option<WpViewport>,
    /// The logical size from the last configure.
    size: (u32, u32),
    scale: f64,
    configured: bool,
    /// Whether the compositor put the surface on an output: only then does it count the surface's idle inhibitor.
    mapped: bool,
    frame_pending: bool,
    /// The outputs the compositor says the surface is on (`wl_surface.enter`), the last entered
    /// last.
    entered: Vec<WlOutput>,
    /// The number of the frame whose callback tells a waiter it was presented, where the
    /// compositor has no `wp_presentation`.
    followed: Option<u64>,
    /// Made with the first non-empty blur region of the window; none for a lock surface.
    blur: Option<ExtBackgroundEffectSurfaceV1>,
}

enum Role {
    Layer(LayerRole),
    Toplevel(ToplevelRole),
    Popup(PopupRole),
    Lock(LockRole),
}

impl Surface {
    fn wl_surface(&self) -> &WlSurface {
        match &self.role {
            Role::Layer(role) => role.layer.wl_surface(),
            Role::Toplevel(role) => role.window.wl_surface(),
            Role::Popup(role) => role.popup.wl_surface(),
            Role::Lock(role) => role.surface.wl_surface(),
        }
    }

    fn is_lock(&self) -> bool {
        matches!(self.role, Role::Lock(_))
    }

    fn is(&self, surface: &WlSurface) -> bool {
        self.wl_surface() == surface
    }

    fn shows(&self, window: &Weak<LayerWindow>) -> bool {
        self.window.ptr_eq(window)
    }

    fn shows_adapter(&self, adapter: &Rc<dyn WindowAdapter>) -> bool {
        std::ptr::addr_eq(self.window.as_ptr(), Rc::as_ptr(adapter))
    }

    /// The surface a popup opens from; `None` for the other roles.
    fn parent(&self) -> Option<&WlSurface> {
        match &self.role {
            Role::Layer(_) | Role::Toplevel(_) | Role::Lock(_) => None,
            Role::Popup(role) => Some(&role.parent),
        }
    }

    fn layer_mut(&mut self) -> Option<&mut LayerRole> {
        match &mut self.role {
            Role::Layer(role) => Some(role),
            Role::Toplevel(_) | Role::Popup(_) | Role::Lock(_) => None,
        }
    }

    /// The idle inhibitor slot of a role that has one.
    fn inhibitor_mut(&mut self) -> Option<&mut Option<ZwpIdleInhibitorV1>> {
        match &mut self.role {
            Role::Layer(role) => Some(&mut role.inhibitor),
            Role::Toplevel(role) => Some(&mut role.inhibitor),
            Role::Popup(_) | Role::Lock(_) => None,
        }
    }

    /// Holds the inhibitor while `wanted`; waits for the first frame, which a compositor needs
    /// to count the surface.
    fn sync_inhibitor(
        &mut self,
        wanted: bool,
        manager: Option<&ZwpIdleInhibitManagerV1>,
        qh: &QueueHandle<State>,
    ) {
        if !self.mapped {
            return;
        }
        let wl_surface = self.wl_surface().clone();
        let Some(slot) = self.inhibitor_mut() else {
            return;
        };
        match (wanted, slot.take()) {
            (true, None) => *slot = inhibitor(manager, &wl_surface, qh),
            (true, kept @ Some(_)) => *slot = kept,
            (false, Some(inhibitor)) => inhibitor.destroy(),
            (false, None) => {}
        }
    }

    fn is_popup(&self, popup: &PopupSurface) -> bool {
        matches!(&self.role, Role::Popup(role) if role.popup == *popup)
    }

    /// Whether a configure for the size last asked for is awaited: drawing now would commit a
    /// buffer of the old size, and the configure draws again.
    fn resizing(&self) -> bool {
        matches!(&self.role, Role::Layer(role) if role.resize_until.is_some())
    }

    /// Whether this is a popup of `parent` that takes keys: not a tooltip.
    fn takes_keys_over(&self, parent: &Self) -> bool {
        matches!(&self.role, Role::Popup(role) if !role.tooltip && role.parent == *parent.wl_surface())
    }

    /// Applies the size and scale to Slint, the renderer's target and the viewport or buffer
    /// scale, and sends a layer surface's exclusive zone. Whether that zone differs from the last
    /// one sent.
    fn apply_geometry(&self, window: &LayerWindow) -> bool {
        let (width, height) = self.size;
        let physical = PhysicalSize::new(
            to_physical(width, self.scale),
            to_physical(height, self.scale),
        );
        match &self.viewport {
            Some(viewport) => viewport.set_destination(to_i32(width), to_i32(height)),
            None => self
                .wl_surface()
                .set_buffer_scale(to_i32(round_u32(self.scale).max(1))),
        }
        let mut zone_changed = false;
        if let Role::Layer(LayerRole {
            layer,
            config,
            zone,
            ..
        }) = &self.role
        {
            let value = config.exclusive_zone.value(config.anchor, self.size);
            layer.set_exclusive_zone(value);
            zone_changed = zone.replace(value) != value;
        }
        window.resize(physical);
        window.set_physical_size(physical);
        let slint_window = window.window();
        let scale = narrow(self.scale);
        slint_window.dispatch_event(WindowEvent::ScaleFactorChanged {
            scale_factor: scale,
        });
        slint_window.dispatch_event(WindowEvent::Resized {
            size: LogicalSize::new(
                rendered_logical(physical.width, scale),
                rendered_logical(physical.height, scale),
            ),
        });
        slint_window.request_redraw();
        zone_changed
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // EGL lets go of the surface before the Wayland surface goes (the buffers go with it)
        if let Some(window) = self.window.upgrade() {
            window.detach();
        }
        if let Some(viewport) = self.viewport.take() {
            viewport.destroy();
        }
        if let Some(fractional) = self.fractional.take() {
            fractional.destroy();
        }
        if let Some(inhibitor) = self.inhibitor_mut().and_then(Option::take) {
            inhibitor.destroy();
        }
        if let Some(blur) = self.blur.take() {
            blur.destroy();
        }
    }
}

pub(crate) struct State {
    conn: Connection,
    qh: QueueHandle<Self>,
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    /// What the software renderer's buffers are made from.
    shm: Shm,
    layer_shell: LayerShell,
    /// For popups; without it, Slint draws them inside their windows.
    xdg_shell: Option<XdgShell>,
    /// Present only together with the viewporter, which presents its larger buffers.
    fractional: Option<(WpFractionalScaleManagerV1, WpViewporter)>,
    cursor_shapes: Option<CursorShapeManager>,
    idle_inhibit: Option<ZwpIdleInhibitManagerV1>,
    /// Without it no window is blurred.
    blur_manager: Option<ExtBackgroundEffectManagerV1>,
    /// The flags `blur_manager` last sent; 0 before it sends any.
    blur_capabilities: u32,
    /// Without it a request for a token is answered with none.
    activation: Option<XdgActivationV1>,
    tokens: Vec<PendingToken>,
    next_token: u32,
    /// Without it no output counts as powered off.
    power_manager: Option<ZwlrOutputPowerManagerV1>,
    /// Without it a frame counts as presented when its frame callback comes.
    presentation: Option<WpPresentation>,
    /// The power object of each output, while the manager exists.
    output_powers: Vec<Entry>,
    session_lock_manager: SessionLockState,
    session_lock_supported: bool,
    /// The lock this client holds or has asked for; `None` when `shared.lock` is `Unlocked` or
    /// `Refused`.
    session_lock: Option<SessionLock>,
    /// An unlock was asked for while the compositor hadn't confirmed the lock; it follows the
    /// confirmation, since the protocol allows no unlock before it.
    unlock_when_locked: bool,
    /// The shown lock windows, whether they have a lock surface yet or not.
    lock_windows: Vec<Weak<LayerWindow>>,
    /// The window the keyboard entered whose `keyboard-focused` hook waits for the modifiers event
    /// that follows an `enter`, so a config sees the modifiers that came with it; and whether a
    /// dispatch has passed without that event.
    keyboard_entered: Option<(WindowRef, bool)>,
    /// Whether the keyboard left a lock surface in the events being dispatched.
    lock_keyboard: LockKeyboard<Weak<LayerWindow>>,
    /// How many times this lock made a lock surface again to take the keyboard back.
    keyboard_retakes: u8,
    /// When a lock surface that failed to get its drawing target is made again.
    lock_retry: Option<LockRetry>,
    keyboard: Option<WlKeyboard>,
    /// The held key that repeats, as the text Slint gets.
    repeat: KeyRepeat<SharedString>,
    /// Which keys the keyboard's keymap repeats.
    repeating_keys: RepeatingKeys,
    pointer: Option<SeatPointer>,
    /// The window, a popup's root, the pointer is over and was told so.
    pointer_over: Option<WindowRef>,
    touch: Option<WlTouch>,
    /// The fingers down, each with the window it went down in.
    touches: Touches<Weak<LayerWindow>>,
    /// The seat of the pointer, keyboard and touch.
    seat: Option<WlSeat>,
    /// The seat's last button press, key press or touch down, whose serial a popup's grab and an
    /// activation token need.
    press: Option<Press>,
    /// The surface the keyboard is in, if one of ours.
    keyboard_surface: Option<WlSurface>,
    /// Whether the user types by touch, and in which window.
    touch_typing: TouchTyping<WindowRef>,
    focus: Focus<WindowRef>,
    shared: Rc<Shared>,
    /// The writes of this client's offers that wait for their pipes.
    pub(crate) transfers: Transfers,
    /// The drag that is over one of the windows.
    incoming: Option<data::Drag>,
    /// The number of the last drag that entered a window.
    drag_generation: u64,
    /// The drag that started in one of the windows.
    drag_out: Option<drag_out::DragOut>,
    surfaces: Vec<Surface>,
    /// The reveal strips of hidden windows (`Handle::reveal_strip`).
    strips: Vec<StripSurface>,
    /// When the event loop moves Slint's animation clock.
    pub(crate) clock: Clock,
    /// Set by `slint::quit_event_loop`.
    pub(crate) quit: bool,
}

impl State {
    pub(crate) fn new(
        globals: &GlobalList,
        conn: Connection,
        qh: QueueHandle<Self>,
        shared: Rc<Shared>,
        loop_handle: LoopHandle<'static, Self>,
    ) -> Result<Self, Error> {
        let compositor = CompositorState::bind(globals, &qh).map_err(|source| Error::Bind {
            interface: "wl_compositor",
            source,
        })?;
        let shm = Shm::bind(globals, &qh).map_err(|source| Error::Bind {
            interface: "wl_shm",
            source,
        })?;
        let layer_shell = LayerShell::bind(globals, &qh).map_err(|source| Error::Bind {
            interface: "zwlr_layer_shell_v1",
            source,
        })?;
        // the interfaces bound with `NoEvents` send nothing the platform reads
        let fractional = globals
            .bind::<WpFractionalScaleManagerV1, _, _>(&qh, 1..=1, NoEvents)
            .ok()
            .zip(
                globals
                    .bind::<WpViewporter, _, _>(&qh, 1..=1, NoEvents)
                    .ok(),
            );
        let cursor_shapes = CursorShapeManager::bind(globals, &qh).ok();
        let idle_inhibit = globals.bind(&qh, 1..=1, NoEvents).ok();
        let blur_manager = globals.bind(&qh, 1..=1, BlurCapabilities).ok();
        let activation = globals.bind(&qh, 1..=1, NoEvents).ok();
        let power_manager = globals.bind(&qh, 1..=1, NoEvents).ok();
        let presentation = globals.bind(&qh, 1..=1, NoEvents).ok();
        let xdg_shell = XdgShell::bind(globals, &qh).ok();
        if let Ok(manager) = DataDeviceManagerState::bind(globals, &qh) {
            *shared.clipboard.borrow_mut() =
                Some(Clipboard::new(manager, conn.clone(), qh.clone()));
        }
        let session_lock_manager = SessionLockState::new(globals, &qh);
        let session_lock_supported = globals.contents().with_list(|list| {
            list.iter()
                .any(|global| global.interface == "ext_session_lock_manager_v1")
        });
        Ok(Self {
            registry: RegistryState::new(globals),
            seats: SeatState::new(globals, &qh),
            outputs: OutputState::new(globals, &qh),
            conn,
            qh,
            compositor,
            shm,
            layer_shell,
            xdg_shell,
            fractional,
            cursor_shapes,
            idle_inhibit,
            blur_manager,
            blur_capabilities: 0,
            activation,
            tokens: Vec::new(),
            next_token: 0,
            power_manager,
            output_powers: Vec::new(),
            presentation,
            session_lock_manager,
            session_lock_supported,
            session_lock: None,
            unlock_when_locked: false,
            lock_windows: Vec::new(),
            keyboard_entered: None,
            lock_keyboard: LockKeyboard::default(),
            keyboard_retakes: 0,
            lock_retry: None,
            keyboard: None,
            repeat: KeyRepeat::default(),
            repeating_keys: RepeatingKeys::default(),
            pointer: None,
            pointer_over: None,
            touch: None,
            touches: Touches::default(),
            seat: None,
            press: None,
            keyboard_surface: None,
            touch_typing: TouchTyping::default(),
            focus: Focus::default(),
            shared,
            transfers: Transfers::new(loop_handle),
            incoming: None,
            drag_generation: 0,
            drag_out: None,
            surfaces: Vec::new(),
            strips: Vec::new(),
            clock: Clock::new(),
            quit: false,
        })
    }

    /// Carries out what the windows asked for since the last call.
    pub(crate) fn process_requests(&mut self) {
        let requests = mem::take(&mut *self.shared.requests.borrow_mut());
        for request in requests {
            match request {
                Request::Show(window) => self.show(&window),
                Request::Hide(window) => self.hide(&window),
                Request::Fit(window) => self.fit(&window),
                Request::Cursor(window) => self.show_cursor(&window),
                Request::InputRegion(window) => self.update_input_region(&window),
                Request::Blur(window) => self.update_blur(&window),
                Request::IdleInhibit(window) => self.update_idle_inhibit(&window),
                Request::ActivationToken { window, done } => self.request_token(&window, done),
                Request::Reconfigure(window) => self.reconfigure(&window),
                Request::Move(window) => self.place_popup(&window),
                Request::Keyboard(window) => self.update_touch_keyboard(&window, true),
                Request::Tap { window, position } => self.tap(&window, position),
                Request::DismissTouchTyping => {
                    self.touch_typing.dismiss();
                    self.publish_touch_typing();
                }
                Request::AddStrip(spec) => self.add_strip(spec),
                Request::RemoveStrip(id) => self.strips.retain(|strip| strip.id != id),
                Request::StartDrag(drag) => self.start_drag_out(*drag),
                Request::CancelDrag => self.abort_drag_out(),
                Request::LockSession => self.start_lock(),
                Request::UnlockSession => self.unlock(),
                Request::Key {
                    from,
                    except,
                    text,
                    modifiers,
                    action,
                } => self.send_key(&from, &except, &text, modifiers, action),
            }
        }
        self.start_popups();
        if self
            .lock_retry
            .is_some_and(|retry| retry.at <= Instant::now())
        {
            self.attach_lock_surfaces();
        }
        self.lock_windows.retain(|window| window.strong_count() > 0);
        self.drag_out_window_gone();
        // a window dropped while shown leaves its surface behind
        while let Some(index) = self
            .surfaces
            .iter()
            .position(|surface| surface.window.strong_count() == 0)
        {
            self.remove(index);
        }
    }

    fn show(&mut self, weak: &Weak<LayerWindow>) {
        let Some(window) = weak.upgrade() else { return };
        if self.surfaces.iter().any(|surface| surface.shows(weak)) {
            return;
        }
        window.restore_gl();
        // a window starts active in Slint's eyes, so a lock window's focused field shows a cursor
        // and a focus frame until the first deactivation: with several outputs only the window the
        // compositor gives the keyboard may show one. A layer window with a forward focus loses it
        // for good when deactivated first, so only lock windows are told.
        if window.is_lock_window() && self.focus.current() != Some(&WindowRef(Weak::clone(weak))) {
            window
                .window()
                .dispatch_event(WindowEvent::WindowActiveChanged(false));
        }
        if window.lock_output().is_some() {
            if !self.lock_windows.iter().any(|shown| shown.ptr_eq(weak)) {
                self.lock_windows.push(Weak::clone(weak));
            }
            self.attach_lock_surfaces();
            return;
        }
        match (window.popup(), window.toplevel()) {
            (Some(popup), _) => self.show_popup(weak, &window, popup),
            (None, Some(config)) => self.show_toplevel(weak, &window, config),
            (None, None) => self.show_layer(weak, &window),
        }
    }

    fn hide(&mut self, window: &Weak<LayerWindow>) {
        self.lock_windows.retain(|shown| !shown.ptr_eq(window));
        if let Some(index) = self
            .surfaces
            .iter()
            .position(|surface| surface.shows(window))
        {
            self.remove(index);
        }
        if let Some(window) = window.upgrade() {
            // hover state resets; a later show starts without a pointer inside
            window.window().dispatch_event(WindowEvent::PointerExited);
            window.release_gl();
            window.output_forgotten();
        }
        tell(self.focus.hide(&WindowRef(Weak::clone(window))));
    }

    /// Applies a configure to the surface `find` matches, to the size `size` makes of it; `size`
    /// is `None` for a surface of another role than the configure's.
    fn configured(
        &mut self,
        find: impl Fn(&Surface) -> bool,
        size: impl FnOnce(&Surface) -> Option<(u32, u32)>,
    ) {
        self.before_slint();
        let Some(index) = self.surfaces.iter().position(find) else {
            return;
        };
        let Some(surface) = self.surfaces.get_mut(index) else {
            return;
        };
        let Some(size) = size(surface) else {
            return;
        };
        surface.size = size;
        if let Role::Layer(role) = &mut surface.role {
            role.resize_until = None;
        }
        self.apply_configure(index);
    }

    /// Destroys the surface at `index` and closes its window on Slint's side.
    fn dismiss(&mut self, index: usize) {
        let window = self
            .surfaces
            .get(index)
            .map(|surface| Weak::clone(&surface.window));
        self.remove(index);
        if let Some(window) = window {
            close_in_slint(&window);
        }
    }

    /// Destroys a surface, its popups first, since only the topmost popup may go; Slint closes
    /// those popups, which it still counts as open.
    fn remove(&mut self, index: usize) {
        let Some(wl_surface) = self
            .surfaces
            .get(index)
            .map(|surface| surface.wl_surface().clone())
        else {
            return;
        };
        while let Some(child) = self
            .surfaces
            .iter()
            .rposition(|surface| surface.parent() == Some(&wl_surface))
        {
            self.dismiss(child);
        }
        if let Some(window) = self
            .surfaces
            .get(index)
            .and_then(|surface| surface.window.upgrade())
        {
            window.surface_removed();
            self.drag_surface_gone(&wl_surface);
            self.cancel_touches_in(&window);
            self.touch_typing
                .window_left(&WindowRef(Rc::downgrade(&window)));
            self.publish_touch_typing();
        }
        if self.surfaces.iter().any(|surface| {
            surface.is(&wl_surface)
                && matches!(&surface.role, Role::Layer(role) if role.zone.get() != 0)
        }) {
            self.shared.zone_sync.set(true);
        }
        let was_popup = self
            .surfaces
            .iter()
            .any(|surface| surface.is(&wl_surface) && matches!(surface.role, Role::Popup(_)));
        self.surfaces.retain(|surface| !surface.is(&wl_surface));
        if was_popup {
            self.place_popup_keyboards();
        }
    }

    /// Moves a shown window to the placement it has now. A layer surface keeps everything but its
    /// namespace and output, so only those get a new surface.
    fn reconfigure(&mut self, weak: &Weak<LayerWindow>) {
        let Some(window) = weak.upgrade() else { return };
        let toplevel = window.toplevel();
        let shown_as_toplevel = self
            .surfaces
            .iter()
            .find(|surface| surface.shows(weak))
            .map(|surface| matches!(surface.role, Role::Toplevel(_)));
        match (shown_as_toplevel, toplevel) {
            // a role is for the surface's life: the other one needs a new surface
            (Some(true), None) => {
                self.hide(weak);
                self.show(weak);
                return;
            }
            (Some(true), Some(config)) => {
                self.reconfigure_toplevel(weak, &window, config);
                return;
            }
            (Some(false), Some(_)) if window.popup().is_none() && !window.is_lock_window() => {
                self.hide(weak);
                self.show(weak);
                return;
            }
            _ => {}
        }
        let locking = self.locking();
        let config = window.config();
        let turns_exclusive = self
            .surfaces
            .iter_mut()
            .find(|surface| surface.shows(weak))
            .and_then(Surface::layer_mut)
            .is_some_and(|role| turns_exclusive(locking, &role.config, &config));
        if turns_exclusive {
            // before the new placement is committed: ending a popup's grab hands the keyboard
            // back to what had it before the grab, whatever the compositor chose meanwhile
            self.close_foreign_popups(weak);
        }
        let Some(Surface {
            role: Role::Layer(role),
            size,
            ..
        }) = self.surfaces.iter_mut().find(|surface| surface.shows(weak))
        else {
            return;
        };
        if config == role.config {
            return;
        }
        let new_layer = config.layer != role.config.layer;
        if config.namespace != role.config.namespace
            || config.output != role.config.output
            || (new_layer && !role.changes_layer())
        {
            self.hide(weak);
            self.show(weak);
            return;
        }
        if new_layer {
            role.layer.set_layer(sctk_layer(config.layer));
        }
        let requested = config.anchor.requested_size(window.preferred_size());
        if requested != role.requested {
            role.requested = requested;
            role.resize_until = Some(Instant::now() + CONFIGURE_WAIT);
        }
        role.touch_keyboard &= config.keyboard == KeyboardInteractivity::OnDemand;
        place(
            &role.layer,
            &config,
            keyboard_placed(locking, &config, role.touch_keyboard, role.popup_keyboard),
            role.requested,
            *size,
        );
        role.layer.commit();
        tracing::debug!(namespace = config.namespace, "layer surface moved");
        let zone = config.exclusive_zone.value(config.anchor, *size);
        if role.zone.replace(zone) != zone {
            self.shared.zone_sync.set(true);
        }
        role.config = config;
    }

    fn update_input_region(&self, weak: &Weak<LayerWindow>) {
        let Some(window) = weak.upgrade() else { return };
        let Some(surface) = self
            .surfaces
            .iter()
            .find(|surface| surface.shows(weak) && !surface.is_lock())
        else {
            return;
        };
        let wl_surface = surface.wl_surface();
        self.set_input_region(wl_surface, window.input_region().as_deref());
        wl_surface.commit();
    }

    /// Gives the surface of `weak` the blur regions it has now, to be committed with its next
    /// frame, so that a moving panel's blur arrives with the panel.
    pub(super) fn update_blur(&mut self, weak: &Weak<LayerWindow>) {
        let Some(window) = weak.upgrade() else { return };
        let Some(surface) = self
            .surfaces
            .iter_mut()
            .find(|surface| surface.shows(weak) && !matches!(surface.role, Role::Lock(_)))
        else {
            return;
        };
        let strips: Vec<Rect> = window
            .blur_regions()
            .iter()
            .flat_map(BlurRegion::strips)
            .collect();
        let Some(manager) = &self.blur_manager else {
            return;
        };
        if surface.blur.is_none() && !strips.is_empty() {
            surface.blur =
                Some(manager.get_background_effect(surface.wl_surface(), &self.qh, NoEvents));
        }
        if let Some(blur) = &surface.blur {
            match (strips.is_empty(), Region::new(&self.compositor)) {
                (true, _) => blur.set_blur_region(None),
                (false, Ok(region)) => {
                    for rect in &strips {
                        region.add(rect.x, rect.y, to_i32(rect.width), to_i32(rect.height));
                    }
                    blur.set_blur_region(Some(region.wl_region()));
                }
                (false, Err(error)) => tracing::error!(
                    error = &error as &dyn std::error::Error,
                    "creating a blur region"
                ),
            }
            window.window().request_redraw();
        }
        window.blur_active_changed(self.blur_capable());
    }

    /// Whether the compositor says it blurs now.
    const fn blur_capable(&self) -> bool {
        self.blur_capabilities & Capability::Blur.bits() != 0
    }

    /// Tells every window whether the compositor can blur it now.
    fn blur_capabilities_changed(&self) {
        for surface in &self.surfaces {
            if matches!(surface.role, Role::Lock(_)) {
                continue;
            }
            if let Some(window) = surface.window.upgrade() {
                window.blur_active_changed(self.blur_capable());
            }
        }
    }

    /// Runs the hooks windows ask to run before their frame, for the windows about to draw one.
    pub(crate) fn run_before_frame_hooks(&self) {
        for surface in &self.surfaces {
            if surface.configured
                && !surface.frame_pending
                && !surface.resizing()
                && let Some(window) = surface.window.upgrade()
                && window.wants_redraw()
                && window.can_render()
            {
                window.run_before_frame();
            }
        }
    }

    fn update_idle_inhibit(&mut self, weak: &Weak<LayerWindow>) {
        let Some(window) = weak.upgrade() else { return };
        let Some(surface) = self.surfaces.iter_mut().find(|surface| surface.shows(weak)) else {
            return;
        };
        surface.sync_inhibitor(window.idle_inhibit(), self.idle_inhibit.as_ref(), &self.qh);
    }

    /// Lets `rects` of the surface take pointer input, or all of it for `None`; the caller
    /// commits. The rectangles are in surface coordinates, logical pixels: a new scale keeps them.
    fn set_input_region(&self, surface: &WlSurface, rects: Option<&[Rect]>) {
        let Some(rects) = rects else {
            surface.set_input_region(None);
            return;
        };
        match Region::new(&self.compositor) {
            Ok(region) => {
                for rect in rects {
                    region.add(rect.x, rect.y, to_i32(rect.width), to_i32(rect.height));
                }
                // the surface keeps a copy: the region may go right away
                surface.set_input_region(Some(region.wl_region()));
            }
            Err(error) => tracing::error!(
                error = &error as &dyn std::error::Error,
                "creating an input region"
            ),
        }
    }

    /// Asks for what the content wants now: a layer surface its size, which the next configure
    /// applies; a toplevel its title and size limits; a popup its place.
    fn fit(&mut self, weak: &Weak<LayerWindow>) {
        let Some(window) = weak.upgrade() else { return };
        let Some(surface) = self.surfaces.iter_mut().find(|surface| surface.shows(weak)) else {
            return;
        };
        if let Role::Toplevel(role) = &mut surface.role {
            if send_toplevel_state(role, &window) {
                role.window.commit();
            }
            return;
        }
        let Role::Layer(role) = &mut surface.role else {
            self.place_popup(weak);
            return;
        };
        let requested = role.config.anchor.requested_size(window.preferred_size());
        if role.requested != requested {
            role.requested = requested;
            role.layer.set_size(requested.0, requested.1);
            role.layer.commit();
            role.resize_until = Some(Instant::now() + CONFIGURE_WAIT);
        }
    }

    /// Ends the wait for a configure that didn't come, so the window draws at the size it has.
    pub(crate) fn expire_resizes(&mut self) {
        let now = Instant::now();
        for surface in &mut self.surfaces {
            let Role::Layer(role) = &mut surface.role else {
                continue;
            };
            if role.resize_until.is_some_and(|until| until <= now) {
                role.resize_until = None;
                tracing::debug!(size = ?role.requested, "no configure for the size asked: drawing at the size it has");
            }
        }
    }

    /// How long until the wait for the nearest configure ends, if any is awaited.
    pub(crate) fn resize_wait_in(&self) -> Option<Duration> {
        let now = Instant::now();
        self.surfaces
            .iter()
            .filter_map(|surface| match &surface.role {
                Role::Layer(role) => role.resize_until,
                _ => None,
            })
            .map(|until| until.saturating_duration_since(now))
            .min()
    }

    /// Applies the size a configure gave a surface; the first one gives it its EGL surface.
    fn apply_configure(&mut self, index: usize) {
        let Some(surface) = self.surfaces.get_mut(index) else {
            return;
        };
        let Some(window) = surface.window.upgrade() else {
            return;
        };
        tracing::debug!(size = ?surface.size, scale = surface.scale, "configure");
        if !surface.configured {
            let physical = PhysicalSize::new(
                to_physical(surface.size.0, surface.scale),
                to_physical(surface.size.1, surface.scale),
            );
            if let Err(error) = window.attach(surface.wl_surface(), physical) {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    "creating what a window draws into"
                );
                let window = Weak::clone(&surface.window);
                if surface.is_lock() {
                    // the lock window stays registered: its surface is made again
                    let failures = self.lock_retry.map_or(0, |retry| retry.failures);
                    self.lock_retry = Some(LockRetry {
                        at: Instant::now() + lock_retry_delay(failures),
                        failures: failures.saturating_add(1),
                    });
                    self.remove(index);
                    return;
                }
                self.hide(&window);
                close_in_slint(&window);
                return;
            }
            surface.configured = true;
            if surface.is_lock() {
                self.lock_retry = None;
            }
        }
        if surface.apply_geometry(&window) {
            self.shared.zone_sync.set(true);
        }
    }

    fn window_of(&self, wl_surface: &WlSurface) -> Option<Rc<LayerWindow>> {
        self.surfaces
            .iter()
            .find(|surface| surface.is(wl_surface))
            .and_then(|surface| surface.window.upgrade())
    }

    /// Moves Slint's animation clock before the first event of a wake-up reaches Slint, so an
    /// animation the event starts begins now (`crate::clock`). Only from event handlers.
    fn before_slint(&mut self) {
        if self.clock.event() {
            clock::move_slint_clock();
        }
    }

    /// Tells the presentation hooks of the window `wl_surface` shows that frame `frame` was
    /// presented; they may change what Slint shows. A surface that went told its hooks then.
    pub(crate) fn frame_presented(&mut self, wl_surface: &WlSurface, frame: u64) {
        let Some(window) = self.window_of(wl_surface) else {
            return;
        };
        self.before_slint();
        window.frame_presented(frame);
    }

    /// Whether an animation runs: one evaluated outside a render, or one a shown window drew in
    /// its last frame (Slint tracks those per window, and the global flag misses them).
    pub(crate) fn animating(&self) -> bool {
        CURRENT_ANIMATION_DRIVER.with(AnimationDriver::has_active_animations)
            || self.surfaces.iter().any(|surface| {
                surface.configured
                    && surface
                        .window
                        .upgrade()
                        .is_some_and(|window| window.window().has_active_animations())
            })
    }

    /// Whether a window would render right now, without waiting for an event.
    pub(crate) fn wants_render(&self) -> bool {
        // a popup that hasn't started has no event coming: the loop turns once more for it
        self.surfaces.iter().any(|surface| {
            matches!(&surface.role, Role::Popup(role) if !matches!(role.start, PopupStart::Started))
        }) || self.surfaces.iter().any(|surface| {
            surface.configured
                && !surface.frame_pending
                && !surface.resizing()
                && surface
                    .window
                    .upgrade()
                    .is_some_and(|window| window.wants_redraw() && window.can_render())
        })
    }

    /// Renders every window that asked for it and isn't waiting for its frame callback.
    pub(crate) fn render(&mut self) {
        let mut lock_drew = false;
        let mut gl_failed = false;
        for surface in &mut self.surfaces {
            if !surface.configured || surface.frame_pending || surface.resizing() {
                continue;
            }
            let Some(window) = surface.window.upgrade() else {
                continue;
            };
            if !window.wants_redraw() || !window.can_render() {
                continue;
            }
            let wl_surface = surface.wl_surface().clone();
            // committed together with the frame, by eglSwapBuffers or the buffer's attach
            wl_surface.frame(&self.qh, FrameCallbackData(wl_surface.clone()));
            surface.frame_pending = true;
            let followed = window.presentation_frame();
            if let (Some(frame), Some(presentation)) = (followed, &self.presentation) {
                let surface = wl_surface.clone();
                presentation.feedback(&wl_surface, &self.qh, Followed { surface, frame });
            }
            match window.render(&wl_surface, &self.shm) {
                // without a frame nothing was committed, and no callback comes
                Ok(committed) => {
                    let drew = committed != Committed::Nothing;
                    surface.frame_pending = drew;
                    lock_drew |= drew && matches!(surface.role, Role::Lock(_));
                    // its callback says a frame is shown where no presentation feedback comes:
                    // without the protocol, or for a frame without damage, which isn't presented
                    let by_callback =
                        self.presentation.is_none() || committed == Committed::Unchanged;
                    if drew && by_callback && followed.is_some() {
                        surface.followed = followed;
                    }
                }
                Err(error) => {
                    tracing::error!(
                        error = &error as &dyn std::error::Error,
                        "rendering a window"
                    );
                    surface.frame_pending = false;
                    gl_failed |= !window.is_software();
                }
            }
        }
        if gl_failed {
            self.shared.recover_context();
        }
        if lock_drew {
            self.check_lock_presented();
        }
        self.sync_zones();
    }
}

/// Closes `window` on Slint's side if it's a popup, after its surface went.
fn close_in_slint(window: &Weak<LayerWindow>) {
    let Some(window) = window.upgrade() else {
        return;
    };
    if let Some(owner) = window.popup().and_then(window::Popup::owner) {
        popup::close(&owner, &window);
    }
}

/// An inhibitor that keeps the session from going idle while `surface` is visible; `None` when the
/// compositor has no `zwp_idle_inhibit_manager_v1`.
fn inhibitor(
    manager: Option<&ZwpIdleInhibitManagerV1>,
    surface: &WlSurface,
    qh: &QueueHandle<State>,
) -> Option<ZwpIdleInhibitorV1> {
    let Some(manager) = manager else {
        tracing::warn!("the compositor can't keep the session from going idle");
        return None;
    };
    // an inhibitor sends no event the platform reads
    Some(manager.create_inhibitor(surface, qh, NoEvents))
}

impl ShmHandler for State {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for State {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }

    registry_handlers![OutputState, SeatState];
}

/// User data of protocol objects sctk doesn't wrap; a local type, since `()` conflicts with
/// sctk's blanket `Dispatch` implementation.
pub(crate) struct NoEvents;

impl<I: Proxy> Dispatch2<I, State> for NoEvents {
    fn event(&self, _: &mut State, _: &I, _: I::Event, _: &Connection, _: &QueueHandle<State>) {}
}

delegate_registry!(State);
delegate_dispatch2!(State);

/// User data of the blur manager: its `capabilities` event.
struct BlurCapabilities;

impl Dispatch2<ExtBackgroundEffectManagerV1, State> for BlurCapabilities {
    fn event(
        &self,
        state: &mut State,
        _: &ExtBackgroundEffectManagerV1,
        event: <ExtBackgroundEffectManagerV1 as Proxy>::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::Event;
        let Event::Capabilities { flags } = event else {
            return;
        };
        let raw = match flags {
            wayland_client::WEnum::Value(flags) => flags.bits(),
            wayland_client::WEnum::Unknown(raw) => raw,
        };
        tracing::debug!(raw, "blur capabilities");
        state.blur_capabilities = raw;
        state.blur_capabilities_changed();
    }
}
