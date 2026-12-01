//! The Wayland side: the connection, the output layout, and the one virtual keyboard and one
//! virtual pointer that every call goes through.

use std::fmt;
use std::fs::File;
use std::io::{self, Write as _};
use std::ops::RangeInclusive;
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use rustix::fs::{MemfdFlags, memfd_create};
use rustix::time::{ClockId, clock_gettime};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_keyboard::{KeyState, KeymapFormat};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_pointer::{Axis, AxisSource, ButtonState};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;
use xkbcommon::xkb::{KeyDirection, Keycode};

use crate::keyboard::{self, Keyboard, chord_key_name};
use crate::{Error, session_socket};

/// Time for clients to bind the new devices and load the keymap: keys sent within ~150 ms of a
/// new keyboard are lost.
const SETTLE: Duration = Duration::from_millis(200);

/// One wheel detent in `wl_pointer.axis` units, as libinput reports it.
const SCROLL_STEP: f64 = 15.0;

/// A pointer button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// The primary button.
    Left,
    /// The secondary button.
    Right,
    /// The wheel's button.
    Middle,
}

impl Button {
    /// The evdev code, from linux/input-event-codes.h.
    fn code(self) -> u32 {
        match self {
            Self::Left => 0x110,
            Self::Right => 0x111,
            Self::Middle => 0x112,
        }
    }
}

/// One virtual keyboard and one virtual pointer on the headless session's seat, which stay until
/// the value is dropped. A held key or button stays held across calls, and the pointer keeps its
/// position.
///
/// Every call is blocking: it sends its events, flushes, and waits for the compositor's answer to a
/// roundtrip, so events reach the compositor in the order of the calls before it returns. The keys
/// are those of the first layout of the session's keymap, `us` unless
/// `ATRIA_TEST_KEYBOARD_LAYOUTS` says otherwise, whatever layout the compositor has active.
pub struct Devices {
    connection: Connection,
    queue: EventQueue<Outputs>,
    outputs: Outputs,
    keyboard: ZwpVirtualKeyboardV1,
    pointer: ZwlrVirtualPointerV1,
    xkb: Keyboard,
    layout: Layout,
    held_keys: Vec<Keycode>,
    held_buttons: Vec<Button>,
    removed: bool,
}

impl fmt::Debug for Devices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Devices")
            .field("layout", &self.layout)
            .field("held_keys", &self.held_keys)
            .field("held_buttons", &self.held_buttons)
            .finish_non_exhaustive()
    }
}

impl Devices {
    /// Connects to the headless session's display and creates the devices, then waits once for
    /// clients to pick them up.
    ///
    /// # Errors
    ///
    /// [`Error::NotInSession`] when `ATRIA_TEST_HEADLESS` is unset, and [`Error::OutsideSession`] when
    /// the display socket lies outside that session's directory: nothing is sent to such a display.
    /// Also when the connection fails or the compositor lacks a protocol the devices need.
    pub fn connect() -> Result<Self, Error> {
        // before anything else: nothing may reach a display outside the session
        let socket = session_socket()?;
        let xkb = Keyboard::from_session()?;
        let stream = UnixStream::connect(&socket).map_err(|source| Error::Connect {
            socket: socket.clone(),
            source,
        })?;
        let connection =
            Connection::from_socket(stream).map_err(|source| Error::Connection { source })?;
        let (globals, mut queue) = registry_queue_init::<Outputs>(&connection)
            .map_err(|source| Error::Globals { source })?;
        let qh = queue.handle();
        let seat: WlSeat = bind(&globals, &qh, 1..=1)?;
        let keyboards: ZwpVirtualKeyboardManagerV1 = bind(&globals, &qh, 1..=1)?;
        let pointers: ZwlrVirtualPointerManagerV1 = bind(&globals, &qh, 1..=1)?;
        let xdg_outputs: ZxdgOutputManagerV1 = bind(&globals, &qh, 1..=3)?;

        let mut outputs = Outputs::default();
        globals.contents().with_list(|list| {
            for global in list
                .iter()
                .filter(|global| global.interface == WlOutput::interface().name)
            {
                let output: WlOutput = globals.registry().bind(global.name, 1, &qh, ());
                xdg_outputs.get_xdg_output(&output, &qh, outputs.0.len());
                outputs.0.push(Rect::default());
            }
        });
        roundtrip(&mut queue, &mut outputs)?;
        let layout = Layout::of(&outputs.0)?;

        let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
        let (keymap, size) = keymap_file(xkb.keymap_text())?;
        keyboard.keymap(KeymapFormat::XkbV1.into(), keymap.as_fd(), size);
        let pointer = pointers.create_virtual_pointer(Some(&seat), &qh, ());
        roundtrip(&mut queue, &mut outputs)?;
        pause(SETTLE);

        Ok(Self {
            connection,
            queue,
            outputs,
            keyboard,
            pointer,
            xkb,
            layout,
            held_keys: Vec::new(),
            held_buttons: Vec::new(),
            removed: false,
        })
    }

    /// Reads the output layout again, so that [`move_to`](Self::move_to) and
    /// [`check_point`](Self::check_point) follow outputs that came, went or changed scale since
    /// [`connect`](Self::connect). A run of timed steps leaves it out: its points were checked
    /// against one layout. The outputs are read over a connection of their own, which ends with
    /// the call.
    ///
    /// # Errors
    ///
    /// As [`connect`](Self::connect) for the connection and the protocols, and [`Error::NoOutputs`]
    /// when the session has none.
    pub fn refresh_layout(&mut self) -> Result<(), Error> {
        let socket = session_socket()?;
        let stream = UnixStream::connect(&socket).map_err(|source| Error::Connect {
            socket: socket.clone(),
            source,
        })?;
        let connection =
            Connection::from_socket(stream).map_err(|source| Error::Connection { source })?;
        let (globals, mut queue) = registry_queue_init::<Outputs>(&connection)
            .map_err(|source| Error::Globals { source })?;
        let qh = queue.handle();
        let xdg_outputs: ZxdgOutputManagerV1 = bind(&globals, &qh, 1..=3)?;
        let mut outputs = Outputs::default();
        globals.contents().with_list(|list| {
            for global in list
                .iter()
                .filter(|global| global.interface == WlOutput::interface().name)
            {
                let output: WlOutput = globals.registry().bind(global.name, 1, &qh, ());
                xdg_outputs.get_xdg_output(&output, &qh, outputs.0.len());
                outputs.0.push(Rect::default());
            }
        });
        roundtrip(&mut queue, &mut outputs)?;
        self.layout = Layout::of(&outputs.0)?;
        Ok(())
    }

    /// Whether the logical point `x`, `y` lies on an output, so that [`move_to`](Self::move_to)
    /// would take it. Sends nothing.
    ///
    /// # Errors
    ///
    /// [`Error::OutsideLayout`] when it does not.
    pub fn check_point(&self, x: i32, y: i32) -> Result<(), Error> {
        self.layout.locate(x, y).map(|_| ())
    }

    /// Presses the key that produces the keysym `keysym_name` (`a`, `Return`, `Alt_L`) and keeps
    /// it held.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownKeysym`] or [`Error::NoKey`] for a name no key of the layout has, or
    /// [`Error::Dispatch`] when the connection breaks.
    pub fn press(&mut self, keysym_name: &str) -> Result<(), Error> {
        let key = self.xkb.keycode(keysym_name)?;
        self.send_key(key, Direction::Down);
        self.sync()
    }

    /// Releases the key that produces `keysym_name`.
    ///
    /// # Errors
    ///
    /// As [`press`](Self::press).
    pub fn release(&mut self, keysym_name: &str) -> Result<(), Error> {
        let key = self.xkb.keycode(keysym_name)?;
        self.send_key(key, Direction::Up);
        self.sync()
    }

    /// Presses and releases the key that produces `keysym_name`.
    ///
    /// # Errors
    ///
    /// As [`press`](Self::press).
    pub fn key(&mut self, keysym_name: &str) -> Result<(), Error> {
        let key = self.xkb.keycode(keysym_name)?;
        self.send_key(key, Direction::Down);
        self.send_key(key, Direction::Up);
        self.sync()
    }

    /// Presses a chord such as `Super+space` or `Ctrl+Shift+t`: the parts before the last `+` are
    /// modifiers, held in order around the key and released in reverse. A modifier is spelled
    /// `Shift`, `Ctrl`, `Alt` or `Super`, or as the keysym name of a key (`Alt_L`); the key is a
    /// keysym name.
    ///
    /// # Errors
    ///
    /// [`Error::BadChord`] for an empty chord or part, and as [`press`](Self::press). Nothing is
    /// sent when any part fails.
    pub fn chord(&mut self, chord: &str) -> Result<(), Error> {
        let keys = chord
            .split('+')
            .map(|part| {
                if part.is_empty() {
                    return Err(Error::BadChord {
                        chord: chord.to_owned(),
                    });
                }
                self.xkb.keycode(chord_key_name(part))
            })
            .collect::<Result<Vec<_>, _>>()?;
        for &key in &keys {
            self.send_key(key, Direction::Down);
        }
        for &key in keys.iter().rev() {
            self.send_key(key, Direction::Up);
        }
        self.sync()
    }

    /// Types `text`, one key per character, with Shift held for the characters that need it
    /// (`*` is Shift and `8`, `A` is Shift and `a`).
    ///
    /// # Errors
    ///
    /// [`Error::NoKeyForCharacter`] naming the first character no key produces; nothing is sent
    /// then.
    pub fn type_text(&mut self, text: &str) -> Result<(), Error> {
        let shift = self.xkb.keycode("Shift_L")?;
        let keys = text
            .chars()
            .map(|character| self.xkb.key_for_character(character))
            .collect::<Result<Vec<_>, _>>()?;
        for (key, shifted) in keys {
            if shifted {
                self.send_key(shift, Direction::Down);
            }
            self.send_key(key, Direction::Down);
            self.send_key(key, Direction::Up);
            if shifted {
                self.send_key(shift, Direction::Up);
            }
            self.sync()?;
        }
        Ok(())
    }

    /// Moves the pointer to the logical point `x`, `y` of the output layout, the coordinates
    /// `swaymsg -t get_outputs` reports.
    ///
    /// # Errors
    ///
    /// [`Error::OutsideLayout`] when the point is on no output, or [`Error::Dispatch`] when the
    /// connection breaks.
    pub fn move_to(&mut self, x: i32, y: i32) -> Result<(), Error> {
        let (x, y) = self.layout.locate(x, y)?;
        self.pointer
            .motion_absolute(time(), x, y, self.layout.width, self.layout.height);
        self.pointer.frame();
        self.sync()
    }

    /// Presses and releases `button`.
    ///
    /// # Errors
    ///
    /// [`Error::Dispatch`] when the connection breaks; so for the other pointer calls.
    pub fn click(&mut self, button: Button) -> Result<(), Error> {
        self.send_button(button, Direction::Down);
        self.send_button(button, Direction::Up);
        self.sync()
    }

    /// Presses `button` and keeps it held.
    ///
    /// # Errors
    ///
    /// As [`click`](Self::click).
    pub fn down(&mut self, button: Button) -> Result<(), Error> {
        self.send_button(button, Direction::Down);
        self.sync()
    }

    /// Releases `button`.
    ///
    /// # Errors
    ///
    /// As [`click`](Self::click).
    pub fn up(&mut self, button: Button) -> Result<(), Error> {
        self.send_button(button, Direction::Up);
        self.sync()
    }

    /// Turns the wheel by `steps` detents on the vertical axis; positive is down.
    ///
    /// # Errors
    ///
    /// As [`click`](Self::click).
    pub fn scroll(&mut self, steps: i32) -> Result<(), Error> {
        self.pointer.axis_source(AxisSource::Wheel);
        self.pointer.axis_discrete(
            time(),
            Axis::VerticalScroll,
            f64::from(steps) * SCROLL_STEP,
            steps,
        );
        self.pointer.frame();
        self.sync()
    }

    /// Releases every key and button still held, leaving the devices on the seat.
    ///
    /// # Errors
    ///
    /// [`Error::Dispatch`] when the connection broke.
    pub fn release_all(&mut self) -> Result<(), Error> {
        while let Some(key) = self.held_keys.pop() {
            self.send_key(key, Direction::Up);
        }
        while let Some(button) = self.held_buttons.pop() {
            self.send_button(button, Direction::Up);
        }
        self.sync()
    }

    /// Releases what is still held and removes the devices from the seat, waiting until the
    /// compositor has them. Dropping does the same without waiting.
    ///
    /// # Errors
    ///
    /// [`Error::Dispatch`] when the connection broke.
    pub fn finish(mut self) -> Result<(), Error> {
        self.remove();
        self.sync()
    }

    fn send_key(&mut self, key: Keycode, direction: Direction) {
        let (state, xkb_direction) = match direction {
            Direction::Down => {
                if !self.held_keys.contains(&key) {
                    self.held_keys.push(key);
                }
                (KeyState::Pressed, KeyDirection::Down)
            }
            Direction::Up => {
                self.held_keys.retain(|&held| held != key);
                (KeyState::Released, KeyDirection::Up)
            }
        };
        self.keyboard
            .key(time(), keyboard::evdev(key), state.into());
        // the compositor keeps no modifier state for a virtual keyboard: it reports what it is told
        let modifiers = self.xkb.update(key, xkb_direction);
        self.keyboard.modifiers(
            modifiers.depressed,
            modifiers.latched,
            modifiers.locked,
            modifiers.group,
        );
    }

    fn send_button(&mut self, button: Button, direction: Direction) {
        let state = match direction {
            Direction::Down => {
                if !self.held_buttons.contains(&button) {
                    self.held_buttons.push(button);
                }
                ButtonState::Pressed
            }
            Direction::Up => {
                self.held_buttons.retain(|&held| held != button);
                ButtonState::Released
            }
        };
        self.pointer.button(time(), button.code(), state);
        self.pointer.frame();
    }

    /// Flushes and waits until the compositor has handled everything sent so far.
    fn sync(&mut self) -> Result<(), Error> {
        roundtrip(&mut self.queue, &mut self.outputs)
    }

    /// Releases what is held and destroys the devices, once.
    fn remove(&mut self) {
        if self.removed {
            return;
        }
        self.removed = true;
        while let Some(key) = self.held_keys.pop() {
            self.send_key(key, Direction::Up);
        }
        while let Some(button) = self.held_buttons.pop() {
            self.send_button(button, Direction::Up);
        }
        self.keyboard.destroy();
        self.pointer.destroy();
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        self.remove();
        // a broken connection removes the devices with it, so there is nobody left to tell
        let _flushed = self.connection.flush();
    }
}

/// Logical outputs, as xdg-output reports them; the event queue's state.
#[derive(Debug, Default)]
struct Outputs(Vec<Rect>);

#[derive(Debug, Default, Clone, Copy)]
struct Rect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

/// The bounding box of all outputs, which absolute pointer motion spans.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Layout {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl Layout {
    fn of(outputs: &[Rect]) -> Result<Self, Error> {
        let outputs = || {
            outputs
                .iter()
                .filter(|output| output.width > 0 && output.height > 0)
        };
        let left = outputs()
            .map(|output| output.x)
            .min()
            .ok_or(Error::NoOutputs)?;
        let top = outputs()
            .map(|output| output.y)
            .min()
            .ok_or(Error::NoOutputs)?;
        let right = outputs()
            .map(|output| output.x.saturating_add(output.width))
            .max()
            .ok_or(Error::NoOutputs)?;
        let bottom = outputs()
            .map(|output| output.y.saturating_add(output.height))
            .max()
            .ok_or(Error::NoOutputs)?;
        Ok(Self {
            x: left,
            y: top,
            width: right.abs_diff(left),
            height: bottom.abs_diff(top),
        })
    }

    /// The position of a layout point relative to the box, as `motion_absolute` takes it.
    fn locate(&self, x: i32, y: i32) -> Result<(u32, u32), Error> {
        let offset = |value: i32, start: i32, extent: u32| {
            u32::try_from(i64::from(value) - i64::from(start))
                .ok()
                .filter(|&offset| offset < extent)
        };
        match (
            offset(x, self.x, self.width),
            offset(y, self.y, self.height),
        ) {
            (Some(x), Some(y)) => Ok((x, y)),
            _ => Err(Error::OutsideLayout {
                x,
                y,
                layout: self.to_string(),
            }),
        }
    }
}

impl fmt::Display for Layout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}x{} at {},{}", self.width, self.height, self.x, self.y)
    }
}

#[derive(Debug, Clone, Copy)]
enum Direction {
    Down,
    Up,
}

/// An event timestamp: milliseconds of the monotonic clock, which the compositor's own input events
/// use too, wrapped to 32 bits like theirs.
fn time() -> u32 {
    let now = clock_gettime(ClockId::Monotonic);
    let millis = now
        .tv_sec
        .wrapping_mul(1000)
        .wrapping_add(now.tv_nsec / 1_000_000);
    u32::try_from(millis & i64::from(u32::MAX)).unwrap_or_default()
}

fn bind<I>(
    globals: &GlobalList,
    qh: &QueueHandle<Outputs>,
    version: RangeInclusive<u32>,
) -> Result<I, Error>
where
    I: Proxy + 'static,
    Outputs: Dispatch<I, ()>,
{
    globals.bind(qh, version, ()).map_err(|source| Error::Bind {
        interface: I::interface().name,
        source,
    })
}

fn roundtrip(queue: &mut EventQueue<Outputs>, outputs: &mut Outputs) -> Result<(), Error> {
    queue
        .roundtrip(outputs)
        .map_err(|source| Error::Dispatch { source })?;
    Ok(())
}

/// The keymap in a memfd, NUL-terminated because the compositor reads it as a C string, and its
/// size with the NUL.
fn keymap_file(text: String) -> Result<(File, u32), Error> {
    let mut bytes = text.into_bytes();
    bytes.push(0);
    let size = u32::try_from(bytes.len()).map_err(|source| Error::KeymapFile {
        source: io::Error::other(source),
    })?;
    let mut file = File::from(
        memfd_create("headless-input-keymap", MemfdFlags::CLOEXEC).map_err(|source| {
            Error::KeymapFile {
                source: source.into(),
            }
        })?,
    );
    file.write_all(&bytes)
        .map_err(|source| Error::KeymapFile { source })?;
    Ok((file, size))
}

#[expect(
    clippy::disallowed_methods,
    reason = "a run is a script of timed steps, and none of its objects gets events that need an answer"
)]
fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

impl Dispatch<WlRegistry, GlobalListContents> for Outputs {
    // an output plugged in during a run doesn't change the layout the steps were checked against
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZxdgOutputV1, usize> for Outputs {
    fn event(
        outputs: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(rect) = outputs.0.get_mut(*index) else {
            return;
        };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => (rect.x, rect.y) = (x, y),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                (rect.width, rect.height) = (width, height);
            }
            _ => {}
        }
    }
}

delegate_noop!(Outputs: ignore WlSeat);
delegate_noop!(Outputs: ignore WlOutput);
delegate_noop!(Outputs: ignore ZxdgOutputManagerV1);
delegate_noop!(Outputs: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(Outputs: ignore ZwpVirtualKeyboardV1);
delegate_noop!(Outputs: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(Outputs: ignore ZwlrVirtualPointerV1);

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn the_layout_spans_all_outputs() {
        let layout = Layout::of(&[
            rect(0, 0, 960, 540),
            rect(960, -100, 1920, 1080),
            rect(5, 5, 0, 0),
        ])
        .unwrap();
        assert_eq!(
            layout,
            Layout {
                x: 0,
                y: -100,
                width: 2880,
                height: 1080
            }
        );
        assert_matches!(Layout::of(&[]), Err(Error::NoOutputs));
        assert_matches!(Layout::of(&[rect(0, 0, 0, 0)]), Err(Error::NoOutputs));
    }

    #[test]
    fn buttons_have_their_evdev_codes() {
        assert_eq!(
            [Button::Left, Button::Right, Button::Middle].map(Button::code),
            [0x110, 0x111, 0x112]
        );
    }

    #[test]
    fn locates_points_inside_the_layout_only() {
        let layout = Layout {
            x: -10,
            y: 20,
            width: 100,
            height: 50,
        };
        assert_eq!(layout.locate(-10, 20).unwrap(), (0, 0));
        assert_eq!(layout.locate(89, 69).unwrap(), (99, 49));
        for (x, y) in [(-11, 20), (90, 20), (0, 19), (0, 70), (i32::MIN, i32::MAX)] {
            assert_matches!(
                layout.locate(x, y),
                Err(Error::OutsideLayout { .. }),
                "{x},{y}"
            );
        }
    }
}
