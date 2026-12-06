use super::{State, Surface, WindowRef, input_barred};
use crate::window::{Scroll, ScrollSource};
use crate::{
    cursor::Cursor,
    scale::narrow,
    window::{InputEvent, LayerWindow},
};
use slint::{
    LogicalPosition,
    platform::{PointerEventButton, WindowAdapter, WindowEvent},
};
use smithay_client_toolkit::seat::pointer::{
    AxisScroll, PointerEvent, PointerEventKind, PointerHandler,
};
use std::{
    mem,
    rc::{Rc, Weak},
};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{
        wl_pointer::{AxisSource, WlPointer},
        wl_surface::WlSurface,
    },
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::WpCursorShapeDeviceV1;

const BTN_LEFT: u32 = 0x110;

const BTN_RIGHT: u32 = 0x111;

const BTN_MIDDLE: u32 = 0x112;

const BTN_SIDE: u32 = 0x113;

const BTN_EXTRA: u32 = 0x114;

const BTN_FORWARD: u32 = 0x115;

const BTN_BACK: u32 = 0x116;

/// The pointer, and the surface of this platform it's in.
pub(super) struct SeatPointer {
    pub(super) wl_pointer: WlPointer,
    /// `None` without `wp_cursor_shape_v1`: the compositor's cursor stays.
    pub(super) shapes: Option<WpCursorShapeDeviceV1>,
    /// The surface and the serial of its `enter`, which setting the cursor needs.
    pub(super) entered: Option<(WlSurface, u32)>,
}

fn pointer_button(code: u32) -> PointerEventButton {
    match code {
        BTN_LEFT => PointerEventButton::Left,
        BTN_RIGHT => PointerEventButton::Right,
        BTN_MIDDLE => PointerEventButton::Middle,
        BTN_SIDE | BTN_BACK => PointerEventButton::Back,
        BTN_EXTRA | BTN_FORWARD => PointerEventButton::Forward,
        _ => PointerEventButton::Other,
    }
}

impl PointerHandler for State {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlPointer,
        events: &[PointerEvent],
    ) {
        self.before_slint();
        for event in events {
            self.note_pointer(event);
            if let PointerEventKind::Enter { .. } = event.kind
                && let Some(on_reveal) = self.strip_revealed_by(&event.surface)
            {
                on_reveal();
                continue;
            }
            let Some(window) = self.window_of(&event.surface) else {
                continue;
            };
            // sway keeps the pointer on the client that asked for the lock until the first lock
            // surface maps, so the shell's own windows still get it for a moment
            if input_barred(self.locking(), window.is_lock_window()) {
                match event.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        window.set_pointer(None);
                        window.window().dispatch_event(WindowEvent::PointerExited);
                        continue;
                    }
                    PointerEventKind::Press { .. }
                    | PointerEventKind::Release { .. }
                    | PointerEventKind::Axis { .. } => {
                        tracing::debug!(
                            "dropping pointer input: the session is locked and the window isn't a lock window"
                        );
                        continue;
                    }
                    PointerEventKind::Leave { .. } => {}
                }
            }
            if !matches!(event.kind, PointerEventKind::Leave { .. }) {
                self.note_lock_activity(&window);
            }
            match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    window.set_pointer(Some(event.position));
                    if let PointerEventKind::Motion { .. } = event.kind
                        && let Some(hook) = window.input_hook()
                    {
                        hook(window.window(), InputEvent::PointerMoved);
                    }
                }
                PointerEventKind::Leave { .. } => window.set_pointer(None),
                _ => {}
            }
            let position = LogicalPosition::new(narrow(event.position.0), narrow(event.position.1));
            let slint_event = match event.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    WindowEvent::PointerMoved { position }
                }
                PointerEventKind::Leave { .. } => WindowEvent::PointerExited,
                PointerEventKind::Press { button, .. } => WindowEvent::PointerPressed {
                    position,
                    button: pointer_button(button),
                },
                PointerEventKind::Release { button, .. } => WindowEvent::PointerReleased {
                    position,
                    button: pointer_button(button),
                },
                // Wayland's axis grows downwards, Slint's delta upwards
                PointerEventKind::Axis {
                    horizontal,
                    vertical,
                    source,
                    ..
                } => {
                    window.scrolling(scroll_of(source, &horizontal, &vertical));
                    WindowEvent::PointerScrolled {
                        position,
                        delta_x: narrow(-scrolled(&horizontal)),
                        delta_y: narrow(-scrolled(&vertical)),
                    }
                }
            };
            window.window().dispatch_event(slint_event);
            // the compositor's cursor stays until a client sets one
            if let PointerEventKind::Enter { .. } = event.kind {
                self.show_cursor(&Rc::downgrade(&window));
            }
        }
        self.publish_touch_typing();
        self.update_pointer_over();
    }
}

impl State {
    /// Notes where the pointer is and which presses a drag could start from.
    fn note_pointer(&mut self, event: &PointerEvent) {
        if let Some(pointer) = &mut self.pointer {
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    pointer.entered = Some((event.surface.clone(), serial));
                    self.shared
                        .drag_origins
                        .borrow_mut()
                        .pointer_moved_surface();
                }
                PointerEventKind::Leave { .. } => {
                    pointer.entered = None;
                    self.shared
                        .drag_origins
                        .borrow_mut()
                        .pointer_moved_surface();
                    // a drag that starts takes the pointer from the window it began in
                    self.drag_out_confirmed(Some(&event.surface));
                }
                PointerEventKind::Press { serial, .. } => {
                    self.touch_typing.button();
                    self.note_press(serial, Some(event.surface.clone()));
                    let window = self.window_of(&event.surface);
                    self.shared.drag_origins.borrow_mut().pressed(
                        serial,
                        event.surface.clone(),
                        window.as_ref().map_or_else(Weak::new, Rc::downgrade),
                    );
                }
                PointerEventKind::Release { .. } => {
                    self.shared.drag_origins.borrow_mut().released();
                }
                _ => {}
            }
        }
    }
}

/// How far a wheel notch scrolls, in logical pixels: Slint's own winit backend's step.
const NOTCH: f64 = 60.0;

/// The logical pixels an axis event scrolls. A wheel reports its notches (`value120`, or
/// `discrete` from older compositors) next to an `absolute` of the compositor's 15 degrees per
/// notch, which would scroll a list a quarter of what users know; a touchpad's continuous scroll
/// is in surface pixels already.
fn scrolled(axis: &AxisScroll) -> f64 {
    if axis.value120 != 0 {
        f64::from(axis.value120) / 120.0 * NOTCH
    } else if axis.discrete != 0 {
        f64::from(axis.discrete) * NOTCH
    } else {
        axis.absolute
    }
}

/// What a scroll event is: its source, which a compositor older than version 5 of `wl_pointer`
/// leaves out (then a notch is a wheel, anything else continuous), and whether it ends the
/// gesture on either axis.
fn scroll_of(source: Option<AxisSource>, horizontal: &AxisScroll, vertical: &AxisScroll) -> Scroll {
    let notched = |axis: &AxisScroll| axis.value120 != 0 || axis.discrete != 0;
    let source = match source {
        Some(AxisSource::Wheel | AxisSource::WheelTilt) => ScrollSource::Wheel,
        Some(AxisSource::Finger) => ScrollSource::Finger,
        Some(AxisSource::Continuous) => ScrollSource::Continuous,
        _ if notched(horizontal) || notched(vertical) => ScrollSource::Wheel,
        _ => ScrollSource::Continuous,
    };
    Scroll {
        source,
        stopped: horizontal.stop || vertical.stop,
    }
}

impl State {
    /// Shows the cursor `window` asks for, if the pointer is in it.
    pub(super) fn show_cursor(&self, window: &Weak<LayerWindow>) {
        let Some(pointer) = &self.pointer else { return };
        let (Some(shapes), Some((surface, serial))) = (&pointer.shapes, &pointer.entered) else {
            return;
        };
        let inside = |shown: &Surface| shown.is(surface) && shown.shows(window);
        if !self.surfaces.iter().any(inside) {
            return;
        }
        let Some(window) = window.upgrade() else {
            return;
        };
        match window.cursor() {
            Cursor::Shape(shape) => shapes.set_shape(*serial, shape),
            Cursor::Hidden => pointer.wl_pointer.set_cursor(*serial, None, 0, 0),
        }
    }

    /// Tells the window the pointer is over, with its popups, and the one it left, after the
    /// pointer's events: the pointer going from a window into its popup is one change of surface
    /// and tells nothing. A window that isn't a lock window never has the pointer while the
    /// session is locked.
    pub(super) fn update_pointer_over(&mut self) {
        let over = self
            .pointer
            .as_ref()
            .and_then(|pointer| pointer.entered.as_ref())
            .and_then(|(surface, _)| self.window_of(surface))
            .map(|window| window.root())
            .filter(|root| !input_barred(self.locking(), root.is_lock_window()))
            .map(|root| WindowRef(Rc::downgrade(&root)));
        if self.pointer_over == over {
            return;
        }
        let left = mem::replace(&mut self.pointer_over, over.clone());
        if let Some(window) = left.and_then(|window| window.0.upgrade()) {
            window.pointer_over_changed(false);
        }
        if let Some(window) = over.and_then(|window| window.0.upgrade()) {
            window.pointer_over_changed(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_back_button_is_back_whichever_code_the_mouse_sends() {
        assert_eq!(pointer_button(BTN_SIDE), PointerEventButton::Back);
        assert_eq!(pointer_button(BTN_BACK), PointerEventButton::Back);
    }

    #[test]
    fn the_forward_button_is_forward_whichever_code_the_mouse_sends() {
        assert_eq!(pointer_button(BTN_EXTRA), PointerEventButton::Forward);
        assert_eq!(pointer_button(BTN_FORWARD), PointerEventButton::Forward);
    }

    #[test]
    fn a_scroll_has_the_source_the_compositor_names_and_ends_with_a_stop() {
        let moving = AxisScroll {
            absolute: 3.0,
            ..AxisScroll::default()
        };
        let stopped = AxisScroll {
            stop: true,
            ..AxisScroll::default()
        };
        let none = AxisScroll::default();
        for (named, source) in [
            (AxisSource::Wheel, ScrollSource::Wheel),
            (AxisSource::WheelTilt, ScrollSource::Wheel),
            (AxisSource::Finger, ScrollSource::Finger),
            (AxisSource::Continuous, ScrollSource::Continuous),
        ] {
            let scroll = scroll_of(Some(named), &none, &moving);
            assert_eq!(
                scroll,
                Scroll {
                    source,
                    stopped: false
                }
            );
        }
        // the fingers lifting: no distance, a stop
        assert_eq!(
            scroll_of(Some(AxisSource::Finger), &none, &stopped),
            Scroll {
                source: ScrollSource::Finger,
                stopped: true
            }
        );
        assert!(scroll_of(Some(AxisSource::Finger), &stopped, &none).stopped);
    }

    #[test]
    fn a_scroll_without_a_source_is_a_wheel_when_it_has_notches() {
        let notch = AxisScroll {
            value120: 120,
            ..AxisScroll::default()
        };
        let discrete = AxisScroll {
            discrete: 1,
            ..AxisScroll::default()
        };
        let smooth = AxisScroll {
            absolute: 2.0,
            ..AxisScroll::default()
        };
        assert_eq!(
            scroll_of(None, &AxisScroll::default(), &notch).source,
            ScrollSource::Wheel
        );
        assert_eq!(
            scroll_of(None, &discrete, &AxisScroll::default()).source,
            ScrollSource::Wheel
        );
        assert_eq!(
            scroll_of(None, &AxisScroll::default(), &smooth).source,
            ScrollSource::Continuous
        );
    }

    #[test]
    fn a_wheel_notch_scrolls_sixty_pixels_and_a_touchpad_its_own_distance() {
        let wheel = |value120, discrete| AxisScroll {
            absolute: 15.0,
            discrete,
            value120,
            ..AxisScroll::default()
        };
        assert_eq!(scrolled(&wheel(120, 1)), 60.0);
        assert_eq!(scrolled(&wheel(-120, -1)), -60.0);
        // a high-resolution wheel's half notch
        assert_eq!(scrolled(&wheel(60, 0)), 30.0);
        // a compositor older than value120
        assert_eq!(scrolled(&wheel(0, 2)), 120.0);
        let touchpad = AxisScroll {
            absolute: 7.25,
            ..AxisScroll::default()
        };
        assert_eq!(scrolled(&touchpad), 7.25);
    }
}
