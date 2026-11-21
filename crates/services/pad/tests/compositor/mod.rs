//! A fake compositor that speaks `zwlr_virtual_pointer_v1` and `zwp_virtual_keyboard_v1` and
//! records what a client does with them. The headless session's sway does the real thing
//! (`crates/runtime/atria/tests/e2e.rs`); this one needs no session and can leave out a
//! protocol, or go away while a device lives.

use std::io::Write as _;
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::fs::FileExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, poll};
use tokio::time::timeout;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::server::{
    zwp_virtual_keyboard_manager_v1::{self, ZwpVirtualKeyboardManagerV1},
    zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
};
use wayland_protocols_wlr::virtual_pointer::v1::server::{
    zwlr_virtual_pointer_manager_v1::{self, ZwlrVirtualPointerManagerV1},
    zwlr_virtual_pointer_v1::{self, ZwlrVirtualPointerV1},
};
use wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use wayland_server::protocol::wl_keyboard::{self, WlKeyboard};
use wayland_server::protocol::wl_pointer::{Axis, AxisSource, ButtonState};
use wayland_server::protocol::wl_seat::{self, WlSeat};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, ListeningSocket, New, WEnum,
};

const PATIENCE: Duration = Duration::from_secs(10);

/// What the compositor saw a client do with the virtual devices.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Seen {
    /// The keyboard's keymap: its text, without the terminating NUL.
    Keymap(String),
    Key {
        key: u32,
        pressed: bool,
    },
    Button {
        button: u32,
        pressed: bool,
    },
    Motion {
        dx: i64,
        dy: i64,
    },
    /// A wheel step: the axis (`0` vertical, `1` horizontal), the value in pixels, and whole
    /// notches if the client said so.
    Scroll {
        axis: u32,
        value: i64,
        notches: Option<i32>,
    },
    AxisSource(u32),
    Frame,
    PointerDestroyed,
    KeyboardDestroyed,
}

/// Which protocols the compositor offers.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Offers {
    pub(crate) pointer: bool,
    pub(crate) keyboard: bool,
    /// The keymap of the seat's own keyboard; `None`: the seat has no keyboard.
    pub(crate) seat_keymap: Option<&'static str>,
}

impl Offers {
    pub(crate) const ALL: Self = Self {
        pointer: true,
        keyboard: true,
        seat_keymap: None,
    };
}

struct State {
    seen: Arc<Mutex<Vec<Seen>>>,
    seat_keymap: Option<&'static str>,
}

impl State {
    fn push(&self, seen: Seen) {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(seen);
    }
}

struct Nobody;

impl ClientData for Nobody {
    fn initialized(&self, _client: ClientId) {}
    fn disconnected(&self, _client: ClientId, _reason: DisconnectReason) {}
}

impl GlobalDispatch<WlSeat, ()> for State {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WlSeat>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let seat = init.init(resource, ());
        if state.seat_keymap.is_some() {
            seat.capabilities(wl_seat::Capability::Keyboard);
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &WlSeat,
        request: wl_seat::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let (wl_seat::Request::GetKeyboard { id }, Some(text)) = (request, state.seat_keymap) {
            let keyboard = init.init(id, ());
            let (fd, size) = keymap_file(text);
            keyboard.keymap(wl_keyboard::KeymapFormat::XkbV1, fd.as_fd(), size);
        }
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlKeyboard,
        _: wl_keyboard::Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

/// `text` and a NUL in a memfd, and the size with the NUL, as the seat's keyboard sends it.
fn keymap_file(text: &str) -> (OwnedFd, u32) {
    let fd = rustix::fs::memfd_create("fake-keymap", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    let mut file = std::fs::File::from(fd);
    file.write_all(text.as_bytes()).unwrap();
    file.write_all(&[0]).unwrap();
    let size = u32::try_from(text.len() + 1).unwrap();
    (file.into(), size)
}

impl GlobalDispatch<ZwlrVirtualPointerManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwlrVirtualPointerManagerV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ZwlrVirtualPointerManagerV1,
        request: zwlr_virtual_pointer_manager_v1::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointer { id, .. }
            | zwlr_virtual_pointer_manager_v1::Request::CreateVirtualPointerWithOutput {
                id, ..
            } => {
                init.init(id, ());
            }
            _ => {}
        }
    }
}

fn pressed(state: WEnum<ButtonState>) -> bool {
    matches!(state, WEnum::Value(ButtonState::Pressed))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "test values are a few pixels"
)]
fn whole(value: f64) -> i64 {
    value.round() as i64
}

impl Dispatch<ZwlrVirtualPointerV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ZwlrVirtualPointerV1,
        request: zwlr_virtual_pointer_v1::Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use zwlr_virtual_pointer_v1::Request;
        match request {
            Request::Motion { dx, dy, .. } => state.push(Seen::Motion {
                dx: whole(dx),
                dy: whole(dy),
            }),
            Request::Button {
                button,
                state: button_state,
                ..
            } => state.push(Seen::Button {
                button,
                pressed: pressed(button_state),
            }),
            Request::Axis { axis, value, .. } => state.push(Seen::Scroll {
                axis: axis_number(axis),
                value: whole(value),
                notches: None,
            }),
            Request::AxisDiscrete {
                axis,
                value,
                discrete,
                ..
            } => state.push(Seen::Scroll {
                axis: axis_number(axis),
                value: whole(value),
                notches: Some(discrete),
            }),
            Request::AxisSource { axis_source } => {
                state.push(Seen::AxisSource(match axis_source {
                    WEnum::Value(AxisSource::Wheel) => 0,
                    _ => 1,
                }));
            }
            Request::Frame => state.push(Seen::Frame),
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, _: &ZwlrVirtualPointerV1, (): &()) {
        state.push(Seen::PointerDestroyed);
    }
}

fn axis_number(axis: WEnum<Axis>) -> u32 {
    match axis {
        WEnum::Value(Axis::VerticalScroll) => 0,
        _ => 1,
    }
}

impl GlobalDispatch<ZwpVirtualKeyboardManagerV1, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<ZwpVirtualKeyboardManagerV1>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ZwpVirtualKeyboardManagerV1,
        request: zwp_virtual_keyboard_manager_v1::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_virtual_keyboard_manager_v1::Request::CreateVirtualKeyboard { id, .. } = request
        {
            init.init(id, ());
        }
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwp_virtual_keyboard_v1::Request::Keymap { fd, size, .. } => {
                state.push(Seen::Keymap(read_keymap(fd, size)));
            }
            zwp_virtual_keyboard_v1::Request::Key {
                key,
                state: key_state,
                ..
            } => state.push(Seen::Key {
                key,
                pressed: key_state == 1,
            }),
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, _: &ZwpVirtualKeyboardV1, (): &()) {
        state.push(Seen::KeyboardDestroyed);
    }
}

/// The keymap in `fd` without its NUL, read as a compositor would: all of `size` bytes.
fn read_keymap(fd: OwnedFd, size: u32) -> String {
    let mut bytes = vec![0; usize::try_from(size).unwrap_or_default()];
    // from the start, as a compositor maps it: the offset is wherever the writer left it
    std::fs::File::from(fd)
        .read_exact_at(&mut bytes, 0)
        .expect("a keymap of the size it said");
    assert_eq!(bytes.pop(), Some(0), "the keymap is NUL-terminated");
    String::from_utf8(bytes).unwrap_or_default()
}

/// The compositor, on a thread of its own.
pub(crate) struct Fake {
    seen: Arc<Mutex<Vec<Seen>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Fake {
    /// Listens on `socket`, offering what `offers` says.
    pub(crate) fn start(socket: &Path, offers: Offers) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let listener = ListeningSocket::bind_absolute(socket.to_owned()).expect("a socket");
        let mut display = wayland_server::Display::<State>::new().expect("a display");
        let mut handle = display.handle();
        handle.create_global::<State, WlSeat, ()>(1, ());
        if offers.pointer {
            handle.create_global::<State, ZwlrVirtualPointerManagerV1, ()>(2, ());
        }
        if offers.keyboard {
            handle.create_global::<State, ZwpVirtualKeyboardManagerV1, ()>(1, ());
        }
        let mut state = State {
            seen: Arc::clone(&seen),
            seat_keymap: offers.seat_keymap,
        };
        let thread = std::thread::spawn({
            let stop = Arc::clone(&stop);
            move || {
                while !stop.load(Ordering::Relaxed) {
                    while let Some(stream) = listener.accept().expect("accepting") {
                        handle
                            .insert_client(stream, Arc::new(Nobody))
                            .expect("a client");
                    }
                    display.dispatch_clients(&mut state).expect("dispatching");
                    display.flush_clients().expect("flushing");
                    let backend = display.backend();
                    let fds = backend.poll_fd();
                    let mut polled = [
                        PollFd::new(&fds, PollFlags::IN),
                        PollFd::new(&listener, PollFlags::IN),
                    ];
                    let tick = rustix::event::Timespec {
                        tv_sec: 0,
                        tv_nsec: 10_000_000,
                    };
                    poll(&mut polled, Some(&tick)).expect("polling");
                }
            }
        });
        Self {
            seen,
            stop,
            thread: Some(thread),
        }
    }

    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Waits until `check` is true of what was seen so far, and returns it.
    pub(crate) async fn seen_until(&self, check: impl Fn(&[Seen]) -> bool) -> Vec<Seen> {
        timeout(PATIENCE, async {
            loop {
                let seen = self.seen();
                if check(&seen) {
                    return seen;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("the compositor never saw it: {:?}", self.seen()))
    }

    /// Forgets what was seen so far.
    pub(crate) fn clear(&self) {
        self.seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap_or_default();
        }
    }
}
