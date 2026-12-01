//! Desktop mode's virtual pointer and keyboard: Wayland's `zwlr_virtual_pointer_v1` and
//! `zwp_virtual_keyboard_v1` on a connection of the service's own, made while `PadPointer` is
//! placed and closed when it goes. They reach the compositor's seat only and need no privilege.
//! The connection is the service's, not the UI thread's: the platform offers no virtual devices,
//! and the seat's keymap read and the close that waits for the compositor would block that thread.
//!
//! The state machine's output stays evdev-coded [`RawEvent`]s; [`Virtual::write`] turns each frame
//! of them into requests.

use std::future::poll_fn;
use std::io::{self, Write as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::path::{Path, PathBuf};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use atria_core::actor::PollNext;
use atria_core::spawn_blocking;
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use rustix::time::{ClockId, clock_gettime};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::net::UnixStream;
use tokio::time::timeout;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_keyboard::{self, KeymapFormat, WlKeyboard};
use wayland_client::protocol::wl_pointer::{Axis, AxisSource, ButtonState};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_seat::{self, Capability, WlSeat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1;

use crate::codes::{
    EV_KEY, EV_REL, EV_SYN, REL_HWHEEL, REL_HWHEEL_HI_RES, REL_WHEEL, REL_WHEEL_HI_RES, REL_X,
    REL_Y, SYN_REPORT,
};
use crate::event::RawEvent;
use crate::{Desktop, DesktopFailure};

/// One wheel notch in `wl_pointer.axis` units, as libinput reports it.
const SCROLL_STEP: f64 = 15.0;
/// A wheel notch in the high-resolution units the state machine counts in.
const NOTCH: f64 = 120.0;
/// How long closing the devices waits for the compositor.
const CLOSE_WAIT: Duration = Duration::from_millis(250);
/// The first evdev code of the buttons; the keys are below it.
const BTN_MISC: u16 = 0x100;

/// The keymap of a seat without a keyboard: the six keys desktop mode sends, as xkb has them
/// (evdev's codes plus 8), which are the same keys in every layout. A seat with a keyboard gets
/// its own keymap instead, so that a client never sees the layout change when the pad types.
const KEYMAP: &str = r#"xkb_keymap {
    xkb_keycodes "atria-pad" {
        minimum = 8;
        maximum = 255;
        <ESC> = 9;
        <RTRN> = 36;
        <UP> = 111;
        <LEFT> = 113;
        <RGHT> = 114;
        <DOWN> = 116;
    };
    xkb_types "atria-pad" {
        type "ONE_LEVEL" {
            modifiers = none;
            map[none] = Level1;
            level_name[Level1] = "Any";
        };
    };
    xkb_compat "atria-pad" {
    };
    xkb_symbols "atria-pad" {
        key <ESC> { type = "ONE_LEVEL", symbols[Group1] = [ Escape ] };
        key <RTRN> { type = "ONE_LEVEL", symbols[Group1] = [ Return ] };
        key <UP> { type = "ONE_LEVEL", symbols[Group1] = [ Up ] };
        key <LEFT> { type = "ONE_LEVEL", symbols[Group1] = [ Left ] };
        key <RGHT> { type = "ONE_LEVEL", symbols[Group1] = [ Right ] };
        key <DOWN> { type = "ONE_LEVEL", symbols[Group1] = [ Down ] };
    };
};
"#;

/// The socket of the compositor this process runs under: `$WAYLAND_DISPLAY`, relative to
/// `$XDG_RUNTIME_DIR` unless it is an absolute path. `None` when either is unset.
pub(crate) fn compositor_socket(
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<PathBuf> {
    let display = var("WAYLAND_DISPLAY").filter(|display| !display.is_empty())?;
    let display = PathBuf::from(display);
    if display.is_absolute() {
        return Some(display);
    }
    let runtime = var("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty())?;
    Some(PathBuf::from(runtime).join(display))
}

/// The event queue's state: what the first round trips learn about the seat, and whether a `sync`
/// came back.
#[derive(Debug, Default)]
struct Client {
    has_keyboard: bool,
    /// The keymap of the seat's keyboard: its file and size.
    keymap: Option<(OwnedFd, u32)>,
    synced: bool,
}

/// The connection with the two virtual devices on the compositor's first seat, for as long as
/// desktop mode is on.
#[derive(Debug)]
pub(crate) struct Virtual {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    socket: AsyncFd<OwnedFd>,
    pointer: ZwlrVirtualPointerV1,
    keyboard: ZwpVirtualKeyboardV1,
    /// What the pointer's frame holds so far, until the `SYN_REPORT` that ends it.
    frame: Frame,
}

/// The pointer motion and wheel steps of one frame of events.
#[derive(Debug, Default)]
struct Frame {
    dx: i32,
    dy: i32,
    /// High-resolution units and whole notches, vertical and horizontal, as the machine counts
    /// them: positive is up and right.
    wheel: i32,
    wheel_notches: i32,
    hwheel: i32,
    hwheel_notches: i32,
    /// Whether anything of the pointer's was sent since the last `frame` request.
    touched: bool,
}

impl PollNext for Virtual {
    type Item = Result<(), Desktop>;

    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.poll_wait(cx).map(Some)
    }
}

impl Virtual {
    /// Connects to the compositor at `socket` and makes a virtual pointer and keyboard on its first
    /// seat, with the keymap uploaded.
    ///
    /// The globals' round trip runs on the blocking pool: libwayland waits for the compositor
    /// there.
    ///
    /// # Errors
    ///
    /// [`DesktopFailure::Unsupported`] when the compositor lacks a protocol the devices need or
    /// has no seat, [`DesktopFailure::Other`] when the connection fails.
    pub(crate) async fn connect(socket: &Path) -> Result<Self, Desktop> {
        let stream = UnixStream::connect(socket).await.map_err(other)?;
        let stream = stream.into_std().map_err(other)?;
        let conn = Connection::from_socket(stream).map_err(other)?;
        let (queue, mut client, seat, pointers, keyboards) = spawn_blocking({
            let conn = conn.clone();
            move || learn(&conn)
        })
        .await
        .map_err(other)??;
        let qh = queue.handle();

        let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
        let (keymap, size) = match client.keymap.take() {
            Some(seats) => seats,
            None => keymap_file(KEYMAP).map_err(other)?,
        };
        keyboard.keymap(KeymapFormat::XkbV1.into(), keymap.as_fd(), size);
        let pointer = pointers.create_virtual_pointer(Some(&seat), &qh, ());

        // a descriptor of its own, so that the reactor owns what it polls
        let poll = conn
            .backend()
            .poll_fd()
            .try_clone_to_owned()
            .map_err(other)?;
        #[expect(
            deprecated,
            reason = "its replacement is unsafe, which this crate denies; the condition it states \
                      holds: the duplicate stays open and the same until the AsyncFd is dropped"
        )]
        let socket = AsyncFd::with_interest(poll, Interest::READABLE).map_err(other)?;
        let devices = Self {
            conn,
            queue,
            client,
            socket,
            pointer,
            keyboard,
            frame: Frame::default(),
        };
        devices.flush().map_err(other)?;
        Ok(devices)
    }

    /// Ready when the compositor sent something, which it has handled by then; the devices have
    /// no events of their own, so this is how a connection the compositor closed or a protocol
    /// error shows. Pending registers the waker with the socket.
    ///
    /// # Errors
    ///
    /// When the connection is broken or the compositor broke the protocol.
    pub(crate) fn poll_wait(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Desktop>> {
        let Self {
            conn,
            queue,
            client,
            socket,
            ..
        } = self;
        loop {
            let mut ready = ready!(socket.poll_read_ready(cx)).map_err(other)?;
            let read = ready.try_io(|fd| match conn.prepare_read() {
                // events are queued already: nothing to read until they are handled
                None => Ok(()),
                // libwayland's read reports a socket with nothing in it as success, so tokio would
                // keep the descriptor ready and this would return at once, forever: ask the
                // socket, and say WouldBlock when it is empty
                Some(guard) if !readable(fd.get_ref()) => {
                    drop(guard);
                    Err(io::ErrorKind::WouldBlock.into())
                }
                Some(guard) => match guard.read() {
                    Ok(_) => Ok(()),
                    Err(WaylandError::Io(error)) => Err(error),
                    Err(error) => Err(io::Error::other(error)),
                },
            });
            match read {
                Ok(Ok(())) => break,
                Ok(Err(error)) => return Poll::Ready(Err(other(error))),
                // readiness cleared: poll again so the waker is registered
                Err(_would_block) => {}
            }
        }
        Poll::Ready(queue.dispatch_pending(client).map(drop).map_err(other))
    }

    /// Ends desktop mode's devices once the compositor has handled everything sent: a `sync` comes
    /// back before the devices are destroyed, since sway drops the `wl_pointer.frame` of a button
    /// release that is followed at once by the destruction of its device, and a client acts on a
    /// button at the frame. Gives up after [`CLOSE_WAIT`]: a compositor that doesn't answer loses
    /// the devices when the connection closes.
    pub(crate) async fn close(mut self) {
        let qh = self.queue.handle();
        let _callback = self.conn.display().sync(&qh, ());
        if self.flush().is_err() {
            return;
        }
        let answered = async {
            while !self.client.synced {
                if poll_fn(|cx| self.poll_wait(cx)).await.is_err() {
                    break;
                }
            }
        };
        // either way the devices go next; a timeout only means the compositor was too slow
        let _answered = timeout(CLOSE_WAIT, answered).await;
    }

    /// Sends the events as requests and flushes. A frame ended by `SYN_REPORT` is one `frame`
    /// request of the pointer.
    ///
    /// # Errors
    ///
    /// When the connection is broken.
    pub(crate) fn write(&mut self, events: &[RawEvent]) -> Result<(), Desktop> {
        let time = time();
        for event in events {
            match (event.kind, event.code) {
                (EV_KEY, code) if code >= BTN_MISC => {
                    self.pointer
                        .button(time, u32::from(code), key_state(event.value));
                    self.frame.touched = true;
                }
                (EV_KEY, code) => {
                    self.keyboard
                        .key(time, u32::from(code), key_state(event.value).into());
                }
                (EV_REL, REL_X) => self.frame.dx += event.value,
                (EV_REL, REL_Y) => self.frame.dy += event.value,
                (EV_REL, REL_WHEEL_HI_RES) => self.frame.wheel += event.value,
                (EV_REL, REL_WHEEL) => self.frame.wheel_notches += event.value,
                (EV_REL, REL_HWHEEL_HI_RES) => self.frame.hwheel += event.value,
                (EV_REL, REL_HWHEEL) => self.frame.hwheel_notches += event.value,
                (EV_SYN, SYN_REPORT) => self.end_frame(time),
                _ => {}
            }
        }
        self.flush().map_err(other)
    }

    fn end_frame(&mut self, time: u32) {
        let frame = std::mem::take(&mut self.frame);
        if frame.dx != 0 || frame.dy != 0 {
            self.pointer
                .motion(time, f64::from(frame.dx), f64::from(frame.dy));
        }
        // the machine's wheel is positive up, Wayland's vertical axis positive down
        self.scroll(
            time,
            Axis::VerticalScroll,
            -frame.wheel,
            -frame.wheel_notches,
        );
        self.scroll(
            time,
            Axis::HorizontalScroll,
            frame.hwheel,
            frame.hwheel_notches,
        );
        if frame.touched || frame.dx != 0 || frame.dy != 0 || frame.wheel != 0 || frame.hwheel != 0
        {
            self.pointer.frame();
        }
    }

    /// A wheel step on `axis`: `units` in the machine's 120 per notch, and `notches` whole ones.
    fn scroll(&self, time: u32, axis: Axis, units: i32, notches: i32) {
        if units == 0 {
            return;
        }
        self.pointer.axis_source(AxisSource::Wheel);
        let value = f64::from(units) / NOTCH * SCROLL_STEP;
        if notches == 0 {
            self.pointer.axis(time, axis, value);
        } else {
            self.pointer.axis_discrete(time, axis, value, notches);
        }
    }

    fn flush(&self) -> io::Result<()> {
        match self.conn.flush() {
            Ok(()) => Ok(()),
            // the socket's buffer is full; the rest goes with the next flush, and our traffic is
            // a few small requests
            Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(error) => Err(io::Error::other(error)),
        }
    }
}

impl Drop for Virtual {
    /// Destroys the devices; what they still hold must have been released first. A broken
    /// connection removes them with it, so a failed flush has nobody left to tell.
    fn drop(&mut self) {
        self.keyboard.destroy();
        self.pointer.destroy();
        let _flushed = self.flush();
    }
}

type Connected = (
    EventQueue<Client>,
    Client,
    WlSeat,
    ZwlrVirtualPointerManagerV1,
    ZwpVirtualKeyboardManagerV1,
);

/// Reads the globals and binds the seat and the two managers, then reads the keymap of the seat's
/// keyboard, if it has one: the virtual keyboard gets the same keymap, so that a client sees the
/// same layout whichever keyboard types. Round trips: runs on the blocking pool.
fn learn(conn: &Connection) -> Result<Connected, Desktop> {
    let (globals, mut queue) = registry_queue_init::<Client>(conn).map_err(other)?;
    let qh = queue.handle();
    let seat = globals.bind::<WlSeat, _, _>(&qh, 1..=9, ());
    let pointers = globals.bind::<ZwlrVirtualPointerManagerV1, _, _>(&qh, 1..=2, ());
    let keyboards = globals.bind::<ZwpVirtualKeyboardManagerV1, _, _>(&qh, 1..=1, ());
    let lacking = (seat.is_err(), pointers.is_err(), keyboards.is_err());
    let (Ok(seat), Ok(pointers), Ok(keyboards)) = (seat, pointers, keyboards) else {
        return Err(unsupported(lacking));
    };
    let mut client = Client::default();
    queue.roundtrip(&mut client).map_err(other)?;
    if client.has_keyboard {
        let keyboard = seat.get_keyboard(&qh, ());
        queue.roundtrip(&mut client).map_err(other)?;
        // the request exists from version 3 of the seat
        if keyboard.version() >= 3 {
            keyboard.release();
        }
    }
    Ok((queue, client, seat, pointers, keyboards))
}

fn unsupported((seat, pointers, keyboards): (bool, bool, bool)) -> Desktop {
    let missing: Vec<_> = [
        (WlSeat::interface().name, seat),
        (ZwlrVirtualPointerManagerV1::interface().name, pointers),
        (ZwpVirtualKeyboardManagerV1::interface().name, keyboards),
    ]
    .into_iter()
    .filter_map(|(name, missing)| missing.then_some(name))
    .collect();
    Desktop::failed(
        DesktopFailure::Unsupported,
        format!("the compositor lacks {}", missing.join(" and ")),
    )
}

fn key_state(value: i32) -> ButtonState {
    if value == 0 {
        ButtonState::Released
    } else {
        ButtonState::Pressed
    }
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

/// The keymap in a sealed memfd, NUL-terminated because the compositor reads it as a C string, and
/// its size with the NUL: the protocol wants a file the compositor can map and trust not to change.
fn keymap_file(text: &str) -> io::Result<(OwnedFd, u32)> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    let size = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    let mut file = std::fs::File::from(memfd_create(
        "atria-pad-keymap",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?);
    file.write_all(&bytes)?;
    fcntl_add_seals(
        &file,
        SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE | SealFlags::SEAL,
    )?;
    Ok((file.into(), size))
}

/// Whether the socket has something to read now.
fn readable(fd: &OwnedFd) -> bool {
    let mut polled = [rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN)];
    let now = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // an error leaves it to the read, which reports it
    rustix::event::poll(&mut polled, Some(&now)).map_or(true, |ready| ready > 0)
}

fn other(error: impl std::fmt::Display) -> Desktop {
    Desktop::failed(DesktopFailure::Other, error)
}

impl Dispatch<WlRegistry, GlobalListContents> for Client {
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

impl Dispatch<WlSeat, ()> for Client {
    fn event(
        client: &mut Self,
        _: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        {
            client.has_keyboard = capabilities.contains(Capability::Keyboard);
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Client {
    fn event(
        client: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Keymap {
            format: WEnum::Value(KeymapFormat::XkbV1),
            fd,
            size,
        } = event
        {
            client.keymap = Some((fd, size));
        }
    }
}

impl Dispatch<WlCallback, ()> for Client {
    fn event(
        client: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            client.synced = true;
        }
    }
}

delegate_noop!(Client: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(Client: ignore ZwlrVirtualPointerV1);
delegate_noop!(Client: ignore ZwpVirtualKeyboardManagerV1);
delegate_noop!(Client: ignore ZwpVirtualKeyboardV1);

#[cfg(test)]
mod tests {
    use xkbcommon::xkb;

    use super::*;
    use crate::codes::{KEY_DOWN, KEY_ENTER, KEY_ESC, KEY_LEFT, KEY_RIGHT, KEY_UP};

    #[test]
    fn the_keymap_compiles_and_the_six_keys_mean_arrows_return_and_escape() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
        let keymap = xkb::Keymap::new_from_string(
            &context,
            KEYMAP.to_owned(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .expect("the keymap compiles");
        let state = xkb::State::new(&keymap);
        for (evdev, name) in [
            (KEY_UP, "Up"),
            (KEY_DOWN, "Down"),
            (KEY_LEFT, "Left"),
            (KEY_RIGHT, "Right"),
            (KEY_ENTER, "Return"),
            (KEY_ESC, "Escape"),
        ] {
            let key = xkb::Keycode::new(u32::from(evdev) + 8);
            assert_eq!(
                xkb::keysym_get_name(state.key_get_one_sym(key)),
                name,
                "evdev key {evdev}"
            );
        }
    }

    #[test]
    fn the_keymap_file_is_sealed_and_ends_in_a_nul() {
        use std::io::{Read as _, Seek as _};

        let (file, size) = keymap_file("abc").unwrap();
        assert_eq!(size, 4);
        let seals = rustix::fs::fcntl_get_seals(&file).unwrap();
        let mut file = std::fs::File::from(file);
        assert!(seals.contains(SealFlags::WRITE | SealFlags::SHRINK | SealFlags::GROW));
        let mut text = Vec::new();
        file.rewind().unwrap();
        file.read_to_end(&mut text).unwrap();
        assert_eq!(text, b"abc\0");
    }
}
