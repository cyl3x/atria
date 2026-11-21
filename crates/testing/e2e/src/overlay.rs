//! A layer surface of the test's own that asks for all keyboard input, on the overlay layer, like
//! a launcher or a screen locker of another program would: sway gives it the keyboard when it
//! maps, also while a session lock is held. It exists for the tests of what the lock does then. A
//! greedy one maps itself again each time it loses the keyboard, as a client that grabs on every
//! map does.

use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, Capability, WlSeat},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

const SIDE: i32 = 64;
const STRIDE: i32 = SIDE * 4;
const BYTES: i32 = STRIDE * SIDE;

/// An overlay layer surface with exclusive keyboard interactivity. It goes when this is dropped.
#[derive(Debug)]
#[must_use = "the overlay unmaps when this drops"]
pub struct Overlay {
    socket: UnixStream,
    stop: Arc<AtomicBool>,
    keyboard: Arc<AtomicBool>,
    keymap: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Overlay {
    /// Maps the surface on the display socket `display` and returns once it is committed; a
    /// `greedy` one maps again whenever it loses the keyboard.
    pub(crate) fn open(display: &Path, namespace: &str, greedy: bool) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let keyboard = Arc::new(AtomicBool::new(false));
        let keymap = Arc::new(AtomicBool::new(false));
        let socket = UnixStream::connect(display).expect("the display socket");
        let ours = socket.try_clone().expect("a second handle on the socket");
        let conn = Connection::from_socket(socket).expect("a connection");
        let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("the globals");
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 1..=4, ()).expect("wl_compositor");
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).expect("wl_shm");
        let shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=4, ()).expect("zwlr_layer_shell_v1");
        let seat: WlSeat = globals.bind(&qh, 1..=7, ()).expect("wl_seat");
        let (surface, layer) = map(&compositor, &shell, namespace, &qh);

        let file = tempfile::tempfile().expect("a file for the pixels");
        file.set_len(BYTES.unsigned_abs().into()).expect("pixels");
        let pool = shm.create_pool(file.as_fd(), BYTES, &qh, ());
        let buffer = pool.create_buffer(0, SIDE, SIDE, STRIDE, wl_shm::Format::Argb8888, &qh, ());
        let mut app = App {
            surface,
            layer,
            buffer,
            stop: Arc::clone(&stop),
            keyboard: Arc::clone(&keyboard),
            keymap: Arc::clone(&keymap),
            again: greedy.then(|| Again {
                compositor: compositor.clone(),
                shell: shell.clone(),
                namespace: namespace.to_owned(),
            }),
        };
        let thread = std::thread::spawn(move || {
            // kept alive for the surface's life
            let _keep = (&file, &pool, &compositor, &shm, &shell, &seat);
            while !app.stop.load(Ordering::Relaxed) {
                if queue.blocking_dispatch(&mut app).is_err() {
                    break;
                }
            }
        });
        Self {
            socket: ours,
            stop,
            keyboard,
            keymap,
            thread: Some(thread),
        }
    }

    /// Whether the compositor has sent this client a keymap: it sends none for a seat with no
    /// active keyboard.
    pub fn has_keymap(&self) -> bool {
        self.keymap.load(Ordering::Relaxed)
    }

    /// Whether the keyboard is on this surface now.
    pub fn keyboard_focused(&self) -> bool {
        self.keyboard.load(Ordering::Relaxed)
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // the thread waits for the next event: cutting the connection ends it, and the compositor
        // unmaps the surface
        drop(self.socket.shutdown(std::net::Shutdown::Both));
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

/// A new layer surface, committed without a buffer: the compositor configures it, and the buffer
/// follows.
fn map(
    compositor: &WlCompositor,
    shell: &ZwlrLayerShellV1,
    namespace: &str,
    qh: &QueueHandle<App>,
) -> (WlSurface, ZwlrLayerSurfaceV1) {
    let surface = compositor.create_surface(qh, ());
    let layer =
        shell.get_layer_surface(&surface, None, Layer::Overlay, namespace.to_owned(), qh, ());
    layer.set_size(SIDE.unsigned_abs(), SIDE.unsigned_abs());
    layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    surface.commit();
    (surface, layer)
}

/// What a greedy overlay maps itself again with.
struct Again {
    compositor: WlCompositor,
    shell: ZwlrLayerShellV1,
    namespace: String,
}

struct App {
    surface: WlSurface,
    layer: ZwlrLayerSurfaceV1,
    buffer: WlBuffer,
    stop: Arc<AtomicBool>,
    keyboard: Arc<AtomicBool>,
    keymap: Arc<AtomicBool>,
    again: Option<Again>,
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
wayland_client::delegate_noop!(App: ignore ZwlrLayerShellV1);

impl Dispatch<ZwlrLayerSurfaceV1, ()> for App {
    fn event(
        app: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure { serial, .. } => {
                layer.ack_configure(serial);
                app.surface.attach(Some(&app.buffer), 0, 0);
                app.surface.commit();
            }
            zwlr_layer_surface_v1::Event::Closed => app.stop.store(true, Ordering::Relaxed),
            _ => {}
        }
    }
}

impl Dispatch<WlSeat, ()> for App {
    fn event(
        _: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && capabilities.contains(Capability::Keyboard)
        {
            seat.get_keyboard(qh, ());
        }
    }
}

impl Dispatch<WlKeyboard, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { .. } => app.keymap.store(true, Ordering::Relaxed),
            wl_keyboard::Event::Enter { .. } => app.keyboard.store(true, Ordering::Relaxed),
            wl_keyboard::Event::Leave { .. } => {
                app.keyboard.store(false, Ordering::Relaxed);
                if let Some(again) = &app.again {
                    app.layer.destroy();
                    app.surface.destroy();
                    (app.surface, app.layer) =
                        map(&again.compositor, &again.shell, &again.namespace, qh);
                }
            }
            _ => {}
        }
    }
}
