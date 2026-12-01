//! A drop target of the test's own: a floating window that takes a drag over it the way a
//! program does, and ends it the way a test picks, which no application in the session does on
//! demand. Everything it sees is kept as a line in [`DropTarget::events`].

use std::io::Read as _;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::{DndAction, WlDataDeviceManager},
    wl_data_offer::{self, WlDataOffer},
    wl_registry::{self, WlRegistry},
    wl_seat::WlSeat,
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, event_created_child};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

const SIDE: i32 = 64;
const STRIDE: i32 = SIDE * 4;
const BYTES: i32 = STRIDE * SIDE;

/// How long the target waits for what a source writes.
const READ_TIMEOUT: Duration = Duration::from_secs(3);

/// What a drop target does with a drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropMode {
    /// Takes the drag, reads it on the drop and says it is finished, when the action is copy or
    /// move.
    Finish,
    /// Takes the drag, reads it on the drop and never says it is finished.
    Never,
    /// Takes the drag and hangs up its connection when it is dropped, as a target that crashed.
    Dies,
    /// Takes nothing: every hover is answered with no type and no action.
    RejectAll,
    /// Takes the drag and asks for what it carries a hundred times, without reading any of it for
    /// a while, as a target that floods does; then reads and finishes as [`Finish`](Self::Finish).
    Greedy,
}

/// A window that takes drags. It closes when dropped.
#[derive(Debug)]
#[must_use = "the window closes when this drops"]
pub struct DropTarget {
    socket: UnixStream,
    stop: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl DropTarget {
    /// Opens the window as the application `app_id` on the display socket `display`, and returns
    /// once it is committed.
    pub(crate) fn open(display: &Path, app_id: &str, mode: DropMode) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let events = Arc::new(Mutex::new(Vec::new()));
        let socket = UnixStream::connect(display).expect("the display socket");
        let kept = socket.try_clone().expect("a second handle on the socket");
        let for_thread = socket.try_clone().expect("a third handle on the socket");
        let conn = Connection::from_socket(socket).expect("a connection");
        let (globals, mut queue) = registry_queue_init::<Target>(&conn).expect("the globals");
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 1..=4, ()).expect("wl_compositor");
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).expect("wl_shm");
        let wm_base: XdgWmBase = globals.bind(&qh, 1..=1, ()).expect("xdg_wm_base");
        let seat: WlSeat = globals.bind(&qh, 1..=5, ()).expect("wl_seat");
        let manager: WlDataDeviceManager = globals
            .bind(&qh, 3..=3, ())
            .expect("wl_data_device_manager 3");
        let device = manager.get_data_device(&seat, &qh, ());
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        toplevel.set_title(app_id.into());
        surface.commit();

        let file = tempfile::tempfile().expect("a file for the pixels");
        file.set_len(BYTES.unsigned_abs().into()).expect("pixels");
        let pool = shm.create_pool(file.as_fd(), BYTES, &qh, ());
        let buffer = pool.create_buffer(0, SIDE, SIDE, STRIDE, wl_shm::Format::Argb8888, &qh, ());
        let mut app = Target {
            surface,
            buffer,
            conn: conn.clone(),
            mode,
            stop: Arc::clone(&stop),
            events: Arc::clone(&events),
            hangup: for_thread,
            offer: None,
            serial: 0,
            accepted: None,
            action: DndAction::empty(),
        };
        let thread = std::thread::spawn(move || {
            // kept alive for the window's life
            let _keep = (
                &file,
                &pool,
                &toplevel,
                &compositor,
                &shm,
                &wm_base,
                &seat,
                &manager,
                &device,
            );
            while !app.stop.load(Ordering::Relaxed) {
                if queue.blocking_dispatch(&mut app).is_err() {
                    break;
                }
            }
            drop(app.hangup.shutdown(std::net::Shutdown::Both));
        });
        Self {
            socket: kept,
            stop,
            events,
            thread: Some(thread),
        }
    }

    /// What the target saw so far, one entry per event in the order they came: `entered`,
    /// `motion`, `left`, `target:TYPE` (the type it accepted; `target:` for none),
    /// `action:copy|move|ask|none` (what the compositor chose), `dropped`, `read:TYPE:TEXT` (what
    /// it read, as a quoted string), `finished`, and where its mode says `died`, `holding` or
    /// `asked:100`.
    #[must_use]
    pub fn events(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many times `event` is in [`events`](Self::events).
    #[must_use]
    pub fn count(&self, event: &str) -> usize {
        self.events().iter().filter(|seen| *seen == event).count()
    }

    /// What the target read of the last drop, if it read.
    #[must_use]
    pub fn read(&self) -> Option<(String, String)> {
        let events = self.events();
        let line = events
            .iter()
            .rev()
            .find_map(|line| line.strip_prefix("read:"))?;
        let (mime, quoted) = line.split_once(':')?;
        let text = quoted.strip_prefix('"')?.strip_suffix('"')?;
        Some((mime.to_owned(), unescape(text)))
    }
}

/// The text a `{:?}` of a string made.
fn unescape(quoted: &str) -> String {
    let mut text = String::new();
    let mut chars = quoted.chars();
    while let Some(char) = chars.next() {
        if char != '\\' {
            text.push(char);
            continue;
        }
        match chars.next() {
            Some('n') => text.push('\n'),
            Some('r') => text.push('\r'),
            Some('t') => text.push('\t'),
            Some(other) => text.push(other),
            None => {}
        }
    }
    text
}

impl Drop for DropTarget {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // the thread waits for the next event: cutting the connection ends it and the window goes
        drop(self.socket.shutdown(std::net::Shutdown::Both));
        drop(self.thread.take());
    }
}

/// The types an offer has, filled by its events.
type Types = Arc<Mutex<Vec<String>>>;

struct Target {
    surface: WlSurface,
    buffer: WlBuffer,
    conn: Connection,
    mode: DropMode,
    stop: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<String>>>,
    hangup: UnixStream,
    /// The offer of the drag over the window.
    offer: Option<WlDataOffer>,
    serial: u32,
    accepted: Option<String>,
    action: DndAction,
}

impl Target {
    fn note(&self, event: impl Into<String>) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.into());
    }

    /// The type to take of what the offer has: a list of files before text.
    fn choose(types: &[String]) -> Option<String> {
        [
            "text/uri-list",
            "text/plain;charset=utf-8",
            "UTF8_STRING",
            "text/plain",
        ]
        .into_iter()
        .find(|wanted| types.iter().any(|offered| offered == wanted))
        .map(str::to_owned)
    }

    /// Reads what the source writes of `mime` into a string, within [`READ_TIMEOUT`].
    fn read(&self, offer: &WlDataOffer, mime: &str) -> Option<String> {
        let (mut reader, writer) = std::io::pipe().ok()?;
        offer.receive(mime.to_owned(), writer.as_fd());
        self.conn.flush().ok()?;
        drop(writer);
        let (sent, received) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            drop(reader.read_to_end(&mut bytes));
            drop(sent.send(bytes));
        });
        let bytes = received.recv_timeout(READ_TIMEOUT).ok()?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Asks a hundred times for `mime` and reads none of it until the source has had to cope with
    /// the pipes that fill.
    fn ask_often(&self, offer: &WlDataOffer, mime: &str) {
        let mut held = Vec::new();
        for _ in 0..100 {
            if let Ok((reader, writer)) = std::io::pipe() {
                offer.receive(mime.to_owned(), writer.as_fd());
                held.push(reader);
            }
        }
        drop(self.conn.flush());
        self.note("asked:100");
        std::thread::spawn(move || {
            std::thread::park_timeout(Duration::from_millis(1500));
            drop(held);
        });
    }

    fn dropped(&mut self) {
        self.note("dropped");
        let Some(offer) = self.offer.take() else {
            return;
        };
        match self.mode {
            DropMode::Dies => {
                self.note("died");
                drop(self.hangup.shutdown(std::net::Shutdown::Both));
            }
            DropMode::RejectAll => {}
            DropMode::Finish | DropMode::Never | DropMode::Greedy => {
                if let (DropMode::Greedy, Some(mime)) = (self.mode, self.accepted.clone()) {
                    self.ask_often(&offer, &mime);
                }
                if let Some(mime) = self.accepted.clone() {
                    let text = self.read(&offer, &mime).unwrap_or_default();
                    self.note(format!("read:{mime}:{text:?}"));
                }
                if self.mode == DropMode::Never {
                    // the offer is never finished, and lives as long as the window
                    self.note("holding");
                } else if matches!(self.action, DndAction::Copy | DndAction::Move) {
                    offer.finish();
                    self.note("finished");
                    offer.destroy();
                }
            }
        }
    }
}

impl Dispatch<WlDataDevice, ()> for Target {
    event_created_child!(Target, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, Types::default())
    ]);

    fn event(
        app: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter { serial, id, .. } => {
                app.note("entered");
                app.serial = serial;
                app.accepted = None;
                app.action = DndAction::empty();
                let Some(offer) = id else { return };
                let types = offer
                    .data::<Types>()
                    .map(|types| types.lock().unwrap_or_else(PoisonError::into_inner).clone())
                    .unwrap_or_default();
                let choice = (app.mode != DropMode::RejectAll)
                    .then(|| Self::choose(&types))
                    .flatten();
                offer.accept(serial, choice.clone());
                if choice.is_some() {
                    offer.set_actions(DndAction::Copy | DndAction::Move, DndAction::Copy);
                } else {
                    offer.set_actions(DndAction::empty(), DndAction::empty());
                }
                app.note(format!("target:{}", choice.clone().unwrap_or_default()));
                app.accepted = choice;
                app.offer = Some(offer);
            }
            wl_data_device::Event::Motion { .. } => app.note("motion"),
            wl_data_device::Event::Leave => app.note("left"),
            wl_data_device::Event::Drop => app.dropped(),
            _ => {}
        }
    }
}

impl Dispatch<WlDataOffer, Types> for Target {
    fn event(
        app: &mut Self,
        _: &WlDataOffer,
        event: wl_data_offer::Event,
        types: &Types,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_offer::Event::Offer { mime_type } => types
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(mime_type),
            wl_data_offer::Event::Action { dnd_action } => {
                let (name, action) = match dnd_action {
                    WEnum::Value(DndAction::Copy) => ("copy", DndAction::Copy),
                    WEnum::Value(DndAction::Move) => ("move", DndAction::Move),
                    WEnum::Value(DndAction::Ask) => ("ask", DndAction::Ask),
                    _ => ("none", DndAction::empty()),
                };
                app.action = action;
                app.note(format!("action:{name}"));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Target {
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

wayland_client::delegate_noop!(Target: ignore WlCompositor);
wayland_client::delegate_noop!(Target: ignore WlShm);
wayland_client::delegate_noop!(Target: ignore WlShmPool);
wayland_client::delegate_noop!(Target: ignore WlBuffer);
wayland_client::delegate_noop!(Target: ignore WlSurface);
wayland_client::delegate_noop!(Target: ignore WlSeat);
wayland_client::delegate_noop!(Target: ignore WlDataDeviceManager);

impl Dispatch<XdgWmBase, ()> for Target {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for Target {
    fn event(
        app: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            app.surface.attach(Some(&app.buffer), 0, 0);
            app.surface.commit();
        }
    }
}

impl Dispatch<XdgToplevel, ()> for Target {
    fn event(
        app: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = event {
            app.stop.store(true, Ordering::Relaxed);
        }
    }
}
