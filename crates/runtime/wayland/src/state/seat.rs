use super::{KeyboardBack, SeatPointer, State, tell};
use crate::first_keymap::FirstKeymap;
use i_slint_core::input::TouchPhase;
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState, keyboard::KeyboardData};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    protocol::{
        wl_keyboard::WlKeyboard,
        wl_seat::{self, WlSeat},
    },
};

impl SeatHandler for State {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}

    fn new_capability(
        &mut self,
        conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        capability: Capability,
    ) {
        // the seats bound at startup get no `new_seat`, only their capabilities
        if let Some(clipboard) = self.shared.clipboard.borrow_mut().as_mut() {
            clipboard.seat(&seat);
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            let data = FirstKeymap::new(
                qh.make_data::<WlKeyboard, _>(KeyboardData::new(seat.clone(), ())),
            );
            match seat.send_constructor::<WlKeyboard>(wl_seat::Request::GetKeyboard {}, data) {
                Ok(keyboard) => {
                    self.keyboard = Some(keyboard);
                    self.seat = Some(seat.clone());
                    if self.lock_keyboard.is_away() {
                        // the compositor answers `get_keyboard` with `enter` on the focused
                        // surface, so this roundtrip's end tells whether a lock surface has it
                        conn.display().sync(qh, KeyboardBack);
                    }
                }
                Err(error) => tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "getting the keyboard"
                ),
            }
        }
        if capability == Capability::Touch && self.touch.is_none() {
            match self.seats.get_touch(qh, &seat) {
                Ok(touch) => {
                    self.seat = Some(seat.clone());
                    self.touch = Some(touch);
                }
                Err(error) => tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "getting the touch"
                ),
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            match self.seats.get_pointer(qh, &seat) {
                Ok(pointer) => {
                    self.seat = Some(seat.clone());
                    self.pointer = Some(SeatPointer {
                        shapes: self
                            .cursor_shapes
                            .as_ref()
                            .map(|shapes| shapes.get_shape_device(&pointer, qh)),
                        wl_pointer: pointer,
                        entered: None,
                    });
                }
                Err(error) => tracing::warn!(
                    error = &error as &dyn std::error::Error,
                    "getting the pointer"
                ),
            }
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            tell(self.focus.remove_keyboard());
            self.repeat.stop();
            keyboard.release();
            self.lock_keyboard.gone();
        }
        if capability == Capability::Touch
            && let Some(touch) = self.touch.take()
        {
            self.shared.drag_origins.borrow_mut().lifted_all();
            self.drag_out_lost(false);
            // a finger the seat no longer reports would stay pressed
            for finger in self.touches.end_all() {
                Self::end_finger(&finger, TouchPhase::Cancelled);
            }
            touch.release();
        }
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            if let Some(shapes) = pointer.shapes {
                shapes.destroy();
            }
            pointer.wl_pointer.release();
            self.shared
                .drag_origins
                .borrow_mut()
                .pointer_moved_surface();
            self.drag_out_lost(true);
            self.update_pointer_over();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
}
