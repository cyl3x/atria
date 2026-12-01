//! A drag source of the test's own: a floating window that starts a drag with the types and the
//! behaviour a test picks, which no application in the session does on demand. The drag starts
//! from the window's own button press, with that press's serial, as the compositor requires.
//! Everything the source sees is kept as a line in [`DragSource::events`].

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::{DndAction, WlDataDeviceManager},
    wl_data_offer::WlDataOffer,
    wl_data_source::{self, WlDataSource},
    wl_pointer::{self, ButtonState, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, Capability, WlSeat},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, event_created_child};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

use crate::selection::{Serves, serve};

const SIDE: i32 = 64;
const STRIDE: i32 = SIDE * 4;
const BYTES: i32 = STRIDE * SIDE;

/// The actions a drag source allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actions {
    /// Only copying.
    Copy,
    /// Only moving.
    Move,
    /// Copying and moving.
    CopyOrMove,
}

impl Actions {
    fn flags(self) -> DndAction {
        match self {
            Self::Copy => DndAction::Copy,
            Self::Move => DndAction::Move,
            Self::CopyOrMove => DndAction::Copy | DndAction::Move,
        }
    }
}

/// A window that drags when the pointer presses the left button in it. It closes when dropped.
#[derive(Debug)]
#[must_use = "the window closes when this drops"]
pub struct DragSource {
    socket: UnixStream,
    stop: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl DragSource {
    /// Opens the window as the application `app_id` on the display socket `display`, offering
    /// `types` with `text` as every type's content, served as `serves` says, and returns once it
    /// is committed.
    pub(crate) fn open(
        display: &Path,
        app_id: &str,
        types: &[&str],
        text: &str,
        serves: Serves,
        actions: Actions,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let events = Arc::new(Mutex::new(Vec::new()));
        let socket = UnixStream::connect(display).expect("the display socket");
        let kept = socket.try_clone().expect("a second handle on the socket");
        let for_thread = socket.try_clone().expect("a third handle on the socket");
        let conn = Connection::from_socket(socket).expect("a connection");
        let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("the globals");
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
        let mut app = App {
            surface,
            buffer,
            manager: manager.clone(),
            device: device.clone(),
            types: types.iter().map(|text| (*text).to_owned()).collect(),
            text: text.to_owned(),
            serves,
            actions,
            stop: Arc::clone(&stop),
            events: Arc::clone(&events),
            held: Vec::new(),
            sources: Vec::new(),
            pointer: None,
            inside: false,
            hangup: for_thread,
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

    /// What the source saw so far, one entry per event in the order they came: `entered` and
    /// `left` for the pointer, `pressed`, `started`, `send:TYPE`, `target:TYPE` (a target accepted
    /// a type; `target:` for none), `action:copy|move|ask|none`, `dropped`, `finished`,
    /// `cancelled`, and `died` when [`Serves::Dies`] hangs up.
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
}

impl Drop for DragSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // the thread waits for the next event: cutting the connection ends it and the window goes
        drop(self.socket.shutdown(std::net::Shutdown::Both));
        drop(self.thread.take());
    }
}

struct App {
    surface: WlSurface,
    buffer: WlBuffer,
    manager: WlDataDeviceManager,
    device: WlDataDevice,
    types: Vec<String>,
    text: String,
    serves: Serves,
    actions: Actions,
    stop: Arc<AtomicBool>,
    events: Arc<Mutex<Vec<String>>>,
    /// The pipes of a source that never writes, open until the window goes.
    held: Vec<OwnedFd>,
    /// The sources of the drags so far, kept until the window goes.
    sources: Vec<WlDataSource>,
    pointer: Option<WlPointer>,
    inside: bool,
    hangup: UnixStream,
}

impl App {
    fn note(&self, event: impl Into<String>) {
        self.events
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event.into());
    }
}

impl Dispatch<WlSeat, ()> for App {
    fn event(
        app: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && capabilities.contains(Capability::Pointer)
            && app.pointer.is_none()
        {
            app.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

impl Dispatch<WlPointer, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { surface, .. } if surface == app.surface => {
                app.inside = true;
                app.note("entered");
            }
            wl_pointer::Event::Leave { .. } => {
                app.inside = false;
                app.note("left");
            }
            wl_pointer::Event::Button {
                serial,
                button: 0x110,
                state: WEnum::Value(ButtonState::Pressed),
                ..
            } if app.inside => {
                app.note("pressed");
                let source = app.manager.create_data_source(qh, ());
                for mime in &app.types {
                    source.offer(mime.clone());
                }
                source.set_actions(app.actions.flags());
                app.device
                    .start_drag(Some(&source), &app.surface, None, serial);
                app.sources.push(source);
                // a source with thousands of types fills the socket, and the request that starts
                // the drag follows them: it must be out before the pointer moves on
                for _ in 0..5000 {
                    if conn.flush().is_ok() {
                        break;
                    }
                    std::thread::park_timeout(std::time::Duration::from_millis(1));
                }
                app.note("started");
            }
            _ => {}
        }
    }
}

impl Dispatch<WlDataSource, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::Send { mime_type, fd } => {
                app.note(format!("send:{mime_type}"));
                if serve(fd, app.serves, &app.text, &app.stop, &mut app.held) {
                    app.note("died");
                    drop(app.hangup.shutdown(std::net::Shutdown::Both));
                }
            }
            wl_data_source::Event::Target { mime_type } => {
                app.note(format!("target:{}", mime_type.unwrap_or_default()));
            }
            wl_data_source::Event::Action { dnd_action } => {
                let name = match dnd_action {
                    WEnum::Value(DndAction::Copy) => "copy",
                    WEnum::Value(DndAction::Move) => "move",
                    WEnum::Value(DndAction::Ask) => "ask",
                    _ => "none",
                };
                app.note(format!("action:{name}"));
            }
            wl_data_source::Event::DndDropPerformed => app.note("dropped"),
            wl_data_source::Event::DndFinished => app.note("finished"),
            wl_data_source::Event::Cancelled => app.note("cancelled"),
            _ => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for App {
    event_created_child!(App, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())
    ]);

    fn event(
        _: &mut Self,
        _: &WlDataDevice,
        _: wl_data_device::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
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

wayland_client::delegate_noop!(App: ignore WlCompositor);
wayland_client::delegate_noop!(App: ignore WlShm);
wayland_client::delegate_noop!(App: ignore WlShmPool);
wayland_client::delegate_noop!(App: ignore WlBuffer);
wayland_client::delegate_noop!(App: ignore WlSurface);
wayland_client::delegate_noop!(App: ignore WlDataDeviceManager);
wayland_client::delegate_noop!(App: ignore WlDataOffer);

impl Dispatch<XdgWmBase, ()> for App {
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

impl Dispatch<XdgSurface, ()> for App {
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

impl Dispatch<XdgToplevel, ()> for App {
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
