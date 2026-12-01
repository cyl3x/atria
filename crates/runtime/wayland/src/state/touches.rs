use super::{Role, State, Surface, WindowRef, input_barred, sctk_keyboard};
use crate::{
    KeyboardInteractivity,
    touch::{self, Finger},
    window::LayerWindow,
};
use i_slint_core::input::TouchPhase;
use slint::platform::WindowAdapter;
use smithay_client_toolkit::{seat::touch::TouchHandler, shell::WaylandSurface};
use std::rc::{Rc, Weak};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_surface::WlSurface, wl_touch::WlTouch},
};

impl TouchHandler for State {
    fn down(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        serial: u32,
        _: u32,
        surface: WlSurface,
        id: i32,
        position: (f64, f64),
    ) {
        self.before_slint();
        // a popup opened by this touch takes its grab with it, as with a click
        self.note_press(serial, None);
        let window = self.window_of(&surface);
        self.shared.drag_origins.borrow_mut().touched(
            serial,
            surface.clone(),
            window.as_ref().map_or_else(Weak::new, Rc::downgrade),
            id,
        );
        if let Some(on_reveal) = self.strip_revealed_by(&surface) {
            on_reveal();
            return;
        }
        let Some(window) = self.window_of(&surface) else {
            return;
        };
        self.finger_down(&window, id, position);
    }

    fn up(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch, _: u32, _: u32, id: i32) {
        self.before_slint();
        self.shared.drag_origins.borrow_mut().lifted(id);
        self.finger_up(id);
    }
    fn motion(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        _: u32,
        id: i32,
        position: (f64, f64),
    ) {
        self.before_slint();
        if let Some(finger) = self.touches.moved(id, position)
            && let Some(window) = finger.window.upgrade()
        {
            window.window().dispatch_event(touch::slint_touch(
                finger.id,
                position,
                TouchPhase::Moved,
            ));
        }
    }

    fn shape(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlTouch,
        _: i32,
        _: f64,
        _: f64,
    ) {
    }

    fn orientation(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch, _: i32, _: f64) {}

    fn cancel(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlTouch) {
        self.before_slint();
        self.shared.drag_origins.borrow_mut().lifted_all();
        for finger in self.touches.end_all() {
            Self::end_finger(&finger, TouchPhase::Cancelled);
        }
    }
}

impl State {
    /// Places the keyboard of a layer surface that a finger touched: exclusive while a text field
    /// of the window is focused (`touch_keyboard_wanted`). `focus_changed` is set when the field's
    /// focus changed, which also ends the touch's claim once no field has it.
    pub(super) fn update_touch_keyboard(&mut self, weak: &Weak<LayerWindow>, focus_changed: bool) {
        let Some(window) = weak.upgrade() else { return };
        let locking = self.locking();
        let text_input = window.text_input_focused();
        if focus_changed {
            if !text_input {
                window.set_touched(false);
            }
            self.touch_typing
                .focus_changed(&WindowRef(Weak::clone(weak)), window.focused_field());
            self.publish_touch_typing();
        }
        let Some(role) = self
            .surfaces
            .iter()
            .find(|surface| surface.shows(weak))
            .and_then(|surface| match &surface.role {
                Role::Layer(role) => Some(role),
                _ => None,
            })
        else {
            return;
        };
        let wanted = touch::touch_keyboard_wanted(
            locking,
            role.config.keyboard,
            window.touched(),
            text_input,
        );
        if wanted == role.touch_keyboard {
            return;
        }
        if wanted {
            // as for a surface that turns exclusive: another window's popup grab would keep the
            // keys from it
            self.close_foreign_popups(weak);
        }
        let Some(role) = self
            .surfaces
            .iter_mut()
            .find(|surface| surface.shows(weak))
            .and_then(Surface::layer_mut)
        else {
            return;
        };
        role.touch_keyboard = wanted;
        role.layer
            .set_keyboard_interactivity(sctk_keyboard(role.keyboard(locking)));
        role.layer.commit();
        tracing::debug!(wanted, "keyboard placed for a touch");
    }

    /// Hands the seat-wide `touch_typing` to the platform's handle when it changed.
    pub(super) fn publish_touch_typing(&self) {
        let kind = self.touch_typing.kind();
        if self.shared.touch_typing.replace(kind) != kind {
            self.shared.locks_changed.set(true);
        }
    }

    /// Whether `window` takes keyboard input at all: a layer window with keyboard interactivity
    /// `none` (an on-screen keyboard's own) doesn't.
    fn takes_keyboard(&self, window: &Weak<LayerWindow>) -> bool {
        !self
            .surfaces
            .iter()
            .find(|surface| surface.shows(window))
            .is_some_and(|surface| {
                matches!(&surface.role, Role::Layer(role)
                    if role.config.keyboard == KeyboardInteractivity::None)
            })
    }

    /// A finger with the compositor's id `wl_id` went down in `window`.
    fn finger_down(&mut self, window: &Rc<LayerWindow>, wl_id: i32, position: (f64, f64)) {
        if input_barred(self.locking(), window.is_lock_window()) {
            tracing::debug!(
                "dropping a touch: the session is locked and the window isn't a lock window"
            );
            return;
        }
        self.note_lock_activity(window);
        let weak = Rc::downgrade(window);
        let finger = self.touches.down(wl_id, Weak::clone(&weak), position);
        window.set_touched(true);
        window
            .window()
            .dispatch_event(touch::slint_touch(finger, position, TouchPhase::Started));
        self.update_touch_keyboard(&weak, false);
    }

    /// The finger with the compositor's id `wl_id` lifted. The window's focus is read after Slint
    /// handled the touch, for `Keyboard.touch-typing`.
    fn finger_up(&mut self, wl_id: i32) {
        let Some(finger) = self.touches.up(wl_id) else {
            return;
        };
        Self::end_finger(&finger, TouchPhase::Ended);
        if let Some(window) = finger.window.upgrade() {
            let takes_keyboard = self.takes_keyboard(&finger.window);
            self.touch_typing.touch_ended(
                WindowRef(Weak::clone(&finger.window)),
                takes_keyboard,
                window.focused_field(),
            );
            self.publish_touch_typing();
        }
    }

    /// A finger put down and lifted at `position` in `window`, as `wl_touch` would, for the
    /// tests' `Request::Tap`; the id is none the compositor uses.
    pub(super) fn tap(&mut self, window: &Weak<LayerWindow>, position: (f64, f64)) {
        const TEST_FINGER: i32 = -1;
        if let Some(window) = window.upgrade() {
            self.finger_down(&window, TEST_FINGER, position);
            self.finger_up(TEST_FINGER);
        }
    }

    /// Tells Slint a finger ended; nothing if its window is gone.
    pub(super) fn end_finger(finger: &Finger<Weak<LayerWindow>>, phase: TouchPhase) {
        if let Some(window) = finger.window.upgrade() {
            window
                .window()
                .dispatch_event(touch::slint_touch(finger.id, finger.position, phase));
        }
    }

    /// Ends the fingers down in windows that aren't lock windows: the lock bars their touch events,
    /// so a finger down before it would otherwise lift as a click in a window under the lock.
    pub(super) fn cancel_touches_outside_the_lock(&mut self) {
        let ended = self.touches.end_in(|window| {
            window
                .upgrade()
                .is_none_or(|window| !window.is_lock_window())
        });
        for finger in ended {
            Self::end_finger(&finger, TouchPhase::Cancelled);
        }
    }

    /// Ends the fingers down in `window`, which has no surface any more.
    pub(super) fn cancel_touches_in(&mut self, window: &Rc<LayerWindow>) {
        let weak = Rc::downgrade(window);
        for finger in self.touches.end_in(|other| other.ptr_eq(&weak)) {
            Self::end_finger(&finger, TouchPhase::Cancelled);
        }
    }
}
