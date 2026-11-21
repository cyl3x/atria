//! A client that owns the clipboard selection with the types and the behaviour a test picks, which
//! `wl-copy` can't: several types at once (a text and a password manager's hint), or a source
//! that is asked for its text and never writes it. It uses `wlr-data-control`, so it needs no
//! window and no input serial.

use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
};
use wayland_client::{Connection, Dispatch, QueueHandle, event_created_child};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1,
    zwlr_data_control_offer_v1::ZwlrDataControlOfferV1,
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1},
};

/// What the source does when a client asks for its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Serves {
    /// Writes the text and closes.
    Text,
    /// Keeps the pipe open and writes nothing, as a source that hangs does.
    Nothing,
    /// Writes without end, as a source that floods does.
    Endless,
    /// Writes one byte every 100 ms and never closes.
    Drip,
    /// Writes bytes that are not UTF-8 and closes.
    BadUtf8,
    /// Hangs up its connection when asked, as a source that crashed.
    Dies,
}

/// What a source does with the pipe of one request. Writes run on a thread of their own, so a
/// reader that keeps its pipe full blocks nobody but it. Returns whether the source hangs up.
pub(crate) fn serve(
    fd: OwnedFd,
    serves: Serves,
    text: &str,
    stop: &Arc<AtomicBool>,
    held: &mut Vec<OwnedFd>,
) -> bool {
    let stop = Arc::clone(stop);
    let text = text.to_owned();
    let mut pipe = std::fs::File::from(fd);
    match serves {
        Serves::Text => {
            std::thread::spawn(move || {
                // a reader that went away is the test's business
                drop(pipe.write_all(text.as_bytes()));
            });
        }
        Serves::BadUtf8 => {
            std::thread::spawn(move || drop(pipe.write_all(&[b'a', 0xff, 0xfe, b'b'])));
        }
        Serves::Endless => {
            std::thread::spawn(move || {
                let chunk = [b'a'; 8192];
                while !stop.load(Ordering::Relaxed) && pipe.write_all(&chunk).is_ok() {}
            });
        }
        Serves::Drip => {
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) && pipe.write_all(b"a").is_ok() {
                    std::thread::park_timeout(std::time::Duration::from_millis(100));
                }
            });
        }
        Serves::Nothing => held.push(pipe.into()),
        Serves::Dies => return true,
    }
    false
}

/// The selection owner. It stops owning the selection when dropped.
#[derive(Debug)]
#[must_use = "the selection is gone when this drops"]
pub struct SelectionOwner {
    socket: UnixStream,
    stop: Arc<AtomicBool>,
    asked: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl SelectionOwner {
    /// Takes the selection on the display socket `display`, offering `types`, and returns once it
    /// is set.
    pub(crate) fn take(display: &Path, types: &[&str], text: &str, serves: Serves) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let asked = Arc::new(AtomicUsize::new(0));
        let socket = UnixStream::connect(display).expect("the display socket");
        let ours = socket.try_clone().expect("a second handle on the socket");
        let conn = Connection::from_socket(socket).expect("a connection");
        let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("the globals");
        let qh = queue.handle();
        let manager: ZwlrDataControlManagerV1 = globals
            .bind(&qh, 1..=2, ())
            .expect("zwlr_data_control_manager_v1");
        let seat: WlSeat = globals.bind(&qh, 1..=7, ()).expect("wl_seat");
        let device = manager.get_data_device(&seat, &qh, ());
        let source = manager.create_data_source(&qh, ());
        for text_type in types {
            source.offer((*text_type).to_owned());
        }
        device.set_selection(Some(&source));
        let mut app = App {
            text: text.to_owned(),
            serves,
            asked: Arc::clone(&asked),
            held: Vec::new(),
            stop: Arc::clone(&stop),
        };
        // the compositor has the selection once it answered this
        queue.roundtrip(&mut app).expect("a roundtrip");
        let thread = std::thread::spawn({
            let stop = Arc::clone(&stop);
            move || {
                // kept alive for the selection's life
                let _keep = (&manager, &seat, &device, &source);
                while !stop.load(Ordering::Relaxed) {
                    if queue.blocking_dispatch(&mut app).is_err() {
                        break;
                    }
                }
            }
        });
        Self {
            socket: ours,
            stop,
            asked,
            thread: Some(thread),
        }
    }

    /// How many times a client asked for the text.
    pub fn asked(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }
}

impl Drop for SelectionOwner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // the thread waits for the next event: cutting the connection ends it
        drop(self.socket.shutdown(std::net::Shutdown::Both));
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

struct App {
    text: String,
    serves: Serves,
    asked: Arc<AtomicUsize>,
    /// The pipes of a source that never writes, open until the owner goes.
    held: Vec<OwnedFd>,
    stop: Arc<AtomicBool>,
}

impl Dispatch<WlRegistry, GlobalListContents> for App {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

wayland_client::delegate_noop!(App: ignore WlSeat);
wayland_client::delegate_noop!(App: ignore ZwlrDataControlManagerV1);
wayland_client::delegate_noop!(App: ignore ZwlrDataControlOfferV1);

impl Dispatch<ZwlrDataControlDeviceV1, ()> for App {
    event_created_child!(App, ZwlrDataControlDeviceV1, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ZwlrDataControlOfferV1, ())
    ]);

    fn event(
        _: &mut Self,
        _: &ZwlrDataControlDeviceV1,
        _: zwlr_data_control_device_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlSourceV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &ZwlrDataControlSourceV1,
        event: zwlr_data_control_source_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_source_v1::Event::Send { fd, .. } = event {
            app.asked.fetch_add(1, Ordering::Relaxed);
            serve(fd, app.serves, &app.text, &app.stop, &mut app.held);
        }
    }
}
