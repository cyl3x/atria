//! A window of the test's own in the session: an `xdg_toplevel` with a small buffer, so that sway
//! maps and tiles it. It exists so that a test needs no terminal installed to have windows.

use std::cell::RefCell;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt as _;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer,
    wl_compositor::WlCompositor,
    wl_keyboard::{self, KeyState, KeymapFormat, WlKeyboard},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, Capability, WlSeat},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ContentHint, ContentPurpose, ZwpTextInputV3},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2, zwp_input_method_v2::ZwpInputMethodV2,
};

thread_local! {
    /// The keymap state of the keyboard of the client that runs on this thread; xkb's state isn't
    /// `Send`, so it can't live in the client's own struct.
    static XKB: RefCell<Option<xkbcommon::xkb::State>> = const { RefCell::new(None) };
}

const SIDE: i32 = 64;
const STRIDE: i32 = SIDE * 4;
const BYTES: i32 = STRIDE * SIDE;

/// What a window's text field says to the compositor's text-input relay, the way a GTK or Qt text
/// field does when it gets the keyboard.
#[derive(Debug, Clone)]
pub struct TextField {
    /// What the field is for: `password`, `pin`, `email`, `number`, or anything else for plain text.
    pub purpose: String,
    /// Whether the field asks for its text to be hidden (the content hint), as a password field
    /// that gives no purpose does.
    pub hidden: bool,
    /// The text around the cursor it sends.
    pub surrounding: String,
    /// The cursor's offset in `surrounding`, in bytes.
    pub cursor: i32,
}

/// A window the test opened. It closes when this is dropped, or when the compositor asks it to.
#[derive(Debug)]
#[must_use = "the window closes when this drops"]
pub struct Client {
    stop: Arc<AtomicBool>,
    socket: UnixStream,
    thread: Option<JoinHandle<()>>,
    written: Arc<Mutex<Vec<String>>>,
    keys: Arc<Mutex<Vec<String>>>,
}

impl Client {
    /// Opens a window of the application `app_id`, titled `title`, on the display socket `display`
    /// and returns once it is committed; the compositor maps it a moment later.
    pub(crate) fn open(
        display: &Path,
        app_id: &str,
        title: &str,
        field: Option<TextField>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let socket = UnixStream::connect(display).expect("the display socket");
        let kept = socket.try_clone().expect("a second handle on the socket");
        let for_thread = socket.try_clone().expect("a third handle on the socket");
        let conn = Connection::from_socket(socket).expect("a connection");
        let (globals, mut queue) = registry_queue_init::<App>(&conn).expect("the globals");
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 1..=4, ()).expect("wl_compositor");
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).expect("wl_shm");
        let wm_base: XdgWmBase = globals.bind(&qh, 1..=1, ()).expect("xdg_wm_base");
        let written = Arc::new(Mutex::new(Vec::new()));
        let keys = Arc::new(Mutex::new(Vec::new()));
        let seat: WlSeat = globals.bind(&qh, 1..=1, ()).expect("wl_seat");
        let text_input = field.map(|field| {
            let manager: ZwpTextInputManagerV3 = globals
                .bind(&qh, 1..=1, ())
                .expect("zwp_text_input_manager_v3");
            let input = manager.get_text_input(&seat, &qh, ());
            (manager, input, field)
        });
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.into());
        toplevel.set_title(title.into());
        surface.commit();

        let file = tempfile::tempfile().expect("a file for the pixels");
        file.set_len(BYTES.unsigned_abs().into()).expect("pixels");
        let pool = shm.create_pool(file.as_fd(), BYTES, &qh, ());
        let buffer = pool.create_buffer(0, SIDE, SIDE, STRIDE, wl_shm::Format::Argb8888, &qh, ());
        let mut app = App {
            surface,
            buffer,
            stop: Arc::clone(&stop),
            field: text_input.as_ref().map(|(_, _, field)| field.clone()),
            pending: Vec::new(),
            written: Arc::clone(&written),
            keys: Arc::clone(&keys),
            keyboard: None,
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
                &text_input,
                &seat,
            );
            while !app.stop.load(Ordering::Relaxed) {
                if queue.blocking_dispatch(&mut app).is_err() {
                    break;
                }
            }
            // the other handles on the socket keep it open, so ending the thread alone wouldn't
            // close the window
            drop(for_thread.shutdown(std::net::Shutdown::Both));
        });
        Self {
            stop,
            socket: kept,
            thread: Some(thread),
            written,
            keys,
        }
    }
}

impl Client {
    /// Whether the compositor asked the window to close.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

impl Client {
    /// What the input method wrote into the field so far, one entry per change in the order they
    /// arrived: `commit:TEXT` for committed text and `delete:BEFORE,AFTER` for deleted text.
    #[must_use]
    pub fn written(&self) -> Vec<String> {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Client {
    /// The keys the window got while it had the keyboard, one entry per press, as the keysym the
    /// window's keymap and the modifiers then held make of it: `BackSpace`, `a`, `B`.
    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        self.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // the thread waits for the next event, so shutting the socket down is what ends it and
        // closes the window now; a join here would still wait for the thread to notice
        // a socket the compositor already closed has nothing left to shut down
        drop(self.socket.shutdown(std::net::Shutdown::Both));
        drop(self.thread.take());
    }
}

struct App {
    surface: WlSurface,
    buffer: WlBuffer,
    stop: Arc<AtomicBool>,
    field: Option<TextField>,
    /// What the relay sent since its last `done`.
    pending: Vec<String>,
    written: Arc<Mutex<Vec<String>>>,
    keys: Arc<Mutex<Vec<String>>>,
    keyboard: Option<WlKeyboard>,
}

wayland_client::delegate_noop!(App: ignore ZwpTextInputManagerV3);

impl Dispatch<WlSeat, ()> for App {
    fn event(
        app: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        // asking for a keyboard the seat doesn't have is an error
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
            && capabilities.contains(Capability::Keyboard)
            && app.keyboard.is_none()
        {
            app.keyboard = Some(seat.get_keyboard(qh, ()));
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
        _: &QueueHandle<Self>,
    ) {
        use xkbcommon::xkb;

        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                // the descriptor's offset is wherever the compositor left it after writing
                let mut text = vec![0; usize::try_from(size).unwrap_or_default()];
                drop(std::fs::File::from(fd).read_exact_at(&mut text, 0));
                let text = text.split(|byte| *byte == 0).next().unwrap_or_default();
                let context = xkb::Context::new(xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
                let keymap = String::from_utf8(text.to_vec()).ok().and_then(|text| {
                    xkb::Keymap::new_from_string(
                        &context,
                        text,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::KEYMAP_COMPILE_NO_FLAGS,
                    )
                });
                XKB.with_borrow_mut(|state| *state = keymap.map(|keymap| xkb::State::new(&keymap)));
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => XKB.with_borrow_mut(|state| {
                if let Some(state) = state {
                    state.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
            }),
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(KeyState::Pressed),
                ..
            } => {
                let name = XKB.with_borrow(|state| {
                    state.as_ref().map(|state| {
                        xkb::keysym_get_name(
                            state.key_get_one_sym(xkb::Keycode::new(key.saturating_add(8))),
                        )
                    })
                });
                app.keys
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(name.unwrap_or_else(|| format!("code:{key}")));
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputV3, ()> for App {
    fn event(
        app: &mut Self,
        input: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { .. } => {
                let Some(field) = &app.field else { return };
                input.enable();
                input.set_surrounding_text(field.surrounding.clone(), field.cursor, field.cursor);
                let purpose = match field.purpose.as_str() {
                    "password" => ContentPurpose::Password,
                    "pin" => ContentPurpose::Pin,
                    "email" => ContentPurpose::Email,
                    "number" => ContentPurpose::Number,
                    _ => ContentPurpose::Normal,
                };
                let hint = if field.hidden {
                    ContentHint::HiddenText | ContentHint::SensitiveData
                } else {
                    ContentHint::None
                };
                input.set_content_type(hint, purpose);
                input.commit();
            }
            zwp_text_input_v3::Event::CommitString { text: Some(text) } => {
                app.pending.push(format!("commit:{text}"));
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => app
                .pending
                .push(format!("delete:{before_length},{after_length}")),
            zwp_text_input_v3::Event::Done { .. } => {
                app.written
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .append(&mut app.pending);
            }
            _ => {}
        }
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

/// Another client's input method, which holds the seat's one input method object until this is
/// dropped; a second one is told `unavailable`.
#[derive(Debug)]
#[must_use = "the input method is released when this drops"]
pub struct InputMethodHolder {
    socket: UnixStream,
    thread: Option<JoinHandle<()>>,
}

impl InputMethodHolder {
    pub(crate) fn open(display: &Path) -> Self {
        let socket = UnixStream::connect(display).expect("the display socket");
        let kept = socket.try_clone().expect("a second handle on the socket");
        let conn = Connection::from_socket(socket).expect("a connection");
        let (globals, mut queue) = registry_queue_init::<Holder>(&conn).expect("the globals");
        let qh = queue.handle();
        let manager: ZwpInputMethodManagerV2 = globals
            .bind(&qh, 1..=1, ())
            .expect("zwp_input_method_manager_v2");
        let seat: WlSeat = globals.bind(&qh, 1..=1, ()).expect("wl_seat");
        let method = manager.get_input_method(&seat, &qh, ());
        // the object is real once the compositor has seen the request
        queue.roundtrip(&mut Holder).expect("a round trip");
        let thread = std::thread::spawn(move || {
            let _keep = (&manager, &seat, &method);
            while queue.blocking_dispatch(&mut Holder).is_ok() {}
        });
        Self {
            socket: kept,
            thread: Some(thread),
        }
    }
}

impl Drop for InputMethodHolder {
    fn drop(&mut self) {
        drop(self.socket.shutdown(std::net::Shutdown::Both));
        drop(self.thread.take());
    }
}

struct Holder;

impl Dispatch<WlRegistry, GlobalListContents> for Holder {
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

wayland_client::delegate_noop!(Holder: ignore WlSeat);
wayland_client::delegate_noop!(Holder: ignore ZwpInputMethodManagerV2);
wayland_client::delegate_noop!(Holder: ignore ZwpInputMethodV2);
