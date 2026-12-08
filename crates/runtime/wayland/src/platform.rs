//! The Slint platform: creates window adapters, runs the event loop, and wakes it from other
//! threads through the event-loop proxy.

use std::{
    cell::{Cell, RefCell},
    fmt, mem,
    ops::ControlFlow,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

use i_slint_core::properties::ChangeTracker;
use slint::{
    EventLoopError, PlatformError, SharedString,
    platform::{Clipboard as SlintClipboard, EventLoopProxy, Platform, WindowAdapter},
};
use smithay_client_toolkit::reexports::{
    calloop::{EventLoop, channel},
    calloop_wayland_source::WaylandSource,
};
use wayland_client::{Connection, globals::registry_queue_init};

use crate::{
    BlurRegion, Error, FrameStats, InputKind, KeyAction, KeyModifiers, LayerConfig, Presentation,
    Rect,
    clipboard::Clipboard,
    clock::{self, Start},
    drag::Origins,
    egl::EglContext,
    state::State,
    strip::{RevealStrip, StripSpec, strip_config, strip_size},
    toplevel::ToplevelConfig,
    window::{LayerWindow, Request},
};

/// A callback of [`Handle::watch_lock`], [`Handle::watch_lock_screen`] or
/// [`Handle::watch_lock_activity`], kept while it answers [`ControlFlow::Continue`].
type Watch<T> = Box<dyn FnMut(T) -> ControlFlow<()>>;

/// How many losses of the GPU context in a row are recovered from; the next draws in software.
const LOSSES_IN_A_ROW: u32 = 3;
/// A loss this soon after the one before is in a row with it.
const IN_A_ROW: Duration = Duration::from_secs(10);

impl Shared {
    /// Keeps `window` among the windows the platform knows, for as long as it lives.
    pub(crate) fn register(&self, window: &Rc<LayerWindow>) {
        let mut windows = self.windows.borrow_mut();
        windows.retain(|window| window.strong_count() > 0);
        windows.push(Rc::downgrade(window));
    }

    /// After a failed render: if the GPU context was lost, makes a new one and has every window
    /// rebuild its renderer on it, drawing again; when that fails, or after [`LOSSES_IN_A_ROW`]
    /// losses each within [`IN_A_ROW`] of the one before, every window draws in software from
    /// now on. Logs once per loss. Does nothing when the context is fine.
    pub(crate) fn recover_context(&self) {
        let Some(context) = self.egl.as_ref().filter(|context| context.usable()) else {
            return;
        };
        if !context.lost() {
            return;
        }
        let now = Instant::now();
        let (before, last) = self.context_losses.get();
        let losses = if last.is_some_and(|last| now.duration_since(last) < IN_A_ROW) {
            before.saturating_add(1)
        } else {
            1
        };
        self.context_losses.set((losses, Some(now)));
        let windows: Vec<Rc<LayerWindow>> = self
            .windows
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let rebuilt = if losses > LOSSES_IN_A_ROW {
            Err(format!("the GPU context was lost {losses} times in a row"))
        } else {
            tracing::warn!("the GPU context was lost, making a new one");
            Ok(())
        };
        if rebuilt.is_ok() {
            context.discard();
            for window in &windows {
                window.clear_gl();
            }
        }
        let rebuilt = rebuilt
            .and_then(|()| context.recreate().map_err(|error| error.to_string()))
            .and_then(|()| {
                windows
                    .iter()
                    .try_for_each(|window| window.rebuild_gl())
                    .map_err(|error| error.to_string())
            });
        match rebuilt {
            Ok(()) => tracing::info!(windows = windows.len(), "recovered from a lost GPU context"),
            Err(error) => {
                tracing::error!(%error, "recovering from a lost GPU context failed, drawing in software");
                context.give_up();
                for window in &windows {
                    window.fall_back_to_software();
                }
            }
        }
    }
}

/// What the platform and its windows share on the UI thread.
pub(crate) struct Shared {
    /// `None` when the windows render in software: by choice, or for want of a GPU context.
    pub(crate) egl: Option<Rc<EglContext>>,
    /// How many losses of `egl` came in a row, and when the last one did.
    context_losses: Cell<(u32, Option<Instant>)>,
    pub(crate) requests: RefCell<Vec<Request>>,
    /// The seat's data device and this client's copy; `None` without `wl_data_device_manager`.
    pub(crate) clipboard: RefCell<Option<Clipboard>>,
    /// The serial of the last button press, key press or touch down, which a copy needs.
    pub(crate) input_serial: Cell<Option<u32>>,
    /// The id of the next reveal strip.
    next_strip: Cell<u64>,
    windows: RefCell<Vec<Weak<LayerWindow>>>,
    /// The outputs as the Wayland state last saw them.
    pub(crate) outputs: RefCell<Vec<Output>>,
    /// Set when `outputs` changed since the callback was last called.
    pub(crate) outputs_changed: Cell<bool>,
    /// The names of the outputs the compositor has powered off, sorted.
    pub(crate) powered_off: RefCell<Vec<String>>,
    /// Set when `powered_off` changed since the callback was last called.
    pub(crate) powered_off_changed: Cell<bool>,
    on_powered_off_changed: RefCell<Option<Box<dyn FnMut()>>>,
    /// Whether the compositor has `xdg_wm_base`, which popups and toplevels need.
    pub(crate) popups: Cell<bool>,
    on_outputs_changed: RefCell<Option<Box<dyn FnMut()>>>,
    /// Set when a layer surface's exclusive zone changed or went since the last roundtrip that
    /// tells the compositor has applied it.
    pub(crate) zone_sync: Cell<bool>,
    /// Set when the compositor has processed a change of a layer surface's exclusive zone since
    /// the callback was last called.
    pub(crate) zones_applied: Cell<bool>,
    on_zones_applied: RefCell<Option<Box<dyn FnMut()>>>,
    /// The locked modifiers the keyboard last reported.
    pub(crate) locks: Cell<KeyLocks>,
    /// The modifiers held while a window of this platform has the keyboard.
    pub(crate) modifiers: Cell<KeyModifiers>,
    /// The kind of text field the user types into by touch; `None` while they don't.
    pub(crate) touch_typing: Cell<Option<InputKind>>,
    /// Set when `locks`, `modifiers` or `touch_typing` changed since the callback was last called.
    pub(crate) locks_changed: Cell<bool>,
    on_locks_changed: RefCell<Option<Box<dyn FnMut()>>>,
    /// Whether the compositor has `ext_session_lock_manager_v1`.
    pub(crate) lock_supported: Cell<bool>,
    /// Whether the config has a kind of lock window, which has no window while no output exists.
    lock_window_kind: Cell<bool>,
    /// Where the session lock is.
    pub(crate) lock: Cell<LockState>,
    /// Set when `lock` changed since the callbacks were last called.
    pub(crate) lock_changed: Cell<bool>,
    on_lock_changed: RefCell<Vec<Watch<LockState>>>,
    /// What the lock windows have of the keyboard and the screen.
    pub(crate) lock_screen: Cell<LockScreen>,
    /// Set when `lock_screen` changed since the callbacks were last called.
    pub(crate) lock_screen_changed: Cell<bool>,
    on_lock_screen_changed: RefCell<Vec<Watch<LockScreen>>>,
    /// Set when a key, pointer or touch event reached a lock window since the callbacks were last
    /// called and not too soon after the last report.
    pub(crate) lock_activity: Cell<bool>,
    last_lock_activity: Cell<Option<Instant>>,
    on_lock_activity: RefCell<Vec<Watch<()>>>,
    /// The press or touch a drag out of a window would start from.
    pub(crate) drag_origins: RefCell<Origins>,
    /// The root window of the drag that is asked for, under way, or waiting for its target to say
    /// it is done; `None` when there is none.
    pub(crate) dragging: RefCell<Option<Weak<LayerWindow>>>,
    /// Set when a drag ended since the callback was last called.
    pub(crate) drag_ended: Cell<bool>,
    on_drag_ended: RefCell<Option<Box<dyn FnMut()>>>,
}

impl Shared {
    /// Calls the outputs callback if the outputs changed. Not from inside a borrow of the state's
    /// parts: the callback creates and drops windows.
    fn notify_outputs(&self) {
        if !self.outputs_changed.replace(false) {
            return;
        }
        let callback = self.on_outputs_changed.borrow_mut().take();
        if let Some(mut callback) = callback {
            callback();
            // unless the callback registered a new one
            let mut slot = self.on_outputs_changed.borrow_mut();
            if slot.is_none() {
                *slot = Some(callback);
            }
        }
    }
}

impl Shared {
    /// Calls the zones callback if the compositor applied a zone change.
    fn notify_zones(&self) {
        if !self.zones_applied.replace(false) {
            return;
        }
        let callback = self.on_zones_applied.borrow_mut().take();
        if let Some(mut callback) = callback {
            callback();
            let mut slot = self.on_zones_applied.borrow_mut();
            if slot.is_none() {
                *slot = Some(callback);
            }
        }
    }
}

impl Shared {
    /// Calls the drag-ended callback if a drag ended.
    fn notify_drag_ended(&self) {
        if !self.drag_ended.replace(false) {
            return;
        }
        let callback = self.on_drag_ended.borrow_mut().take();
        if let Some(mut callback) = callback {
            callback();
            let mut slot = self.on_drag_ended.borrow_mut();
            if slot.is_none() {
                *slot = Some(callback);
            }
        }
    }
}

impl Shared {
    /// Calls the powered-off callback if the set changed.
    fn notify_powered_off(&self) {
        if !self.powered_off_changed.replace(false) {
            return;
        }
        let callback = self.on_powered_off_changed.borrow_mut().take();
        if let Some(mut callback) = callback {
            callback();
            let mut slot = self.on_powered_off_changed.borrow_mut();
            if slot.is_none() {
                *slot = Some(callback);
            }
        }
    }
}

impl Shared {
    /// Calls the lock callbacks if the session lock's state changed. A callback may ask for
    /// another lock or unlock, which is carried out in the next iteration.
    fn notify_lock(&self) {
        if !self.lock_changed.replace(false) {
            return;
        }
        notify_watches(&self.on_lock_changed, self.lock.get());
    }
}

/// Calls every watch in `slot` with `value`, and keeps those that go on, with the ones a watch
/// added meanwhile after them.
fn notify_watches<T: Copy>(slot: &RefCell<Vec<Watch<T>>>, value: T) {
    let mut watches = mem::take(&mut *slot.borrow_mut());
    watches.retain_mut(|watch| watch(value).is_continue());
    let mut slot = slot.borrow_mut();
    watches.append(&mut slot);
    *slot = watches;
}

/// The least time between two reports of activity on a lock window: a moving pointer is two
/// events a second at most.
const LOCK_ACTIVITY_GAP: Duration = Duration::from_millis(500);

impl Shared {
    /// Notes input that reached a lock window; reported by
    /// [`notify_lock_activity`](Self::notify_lock_activity) unless one was reported within
    /// [`LOCK_ACTIVITY_GAP`].
    pub(crate) fn note_lock_activity(&self) {
        let now = Instant::now();
        let recent = self
            .last_lock_activity
            .get()
            .is_some_and(|last| now.duration_since(last) < LOCK_ACTIVITY_GAP);
        if !recent {
            self.last_lock_activity.set(Some(now));
            self.lock_activity.set(true);
        }
    }

    /// Calls the lock activity callbacks if input reached a lock window.
    fn notify_lock_activity(&self) {
        if !self.lock_activity.replace(false) {
            return;
        }
        notify_watches(&self.on_lock_activity, ());
    }

    /// Calls the lock screen callbacks if it changed.
    fn notify_lock_screen(&self) {
        if !self.lock_screen_changed.replace(false) {
            return;
        }
        notify_watches(&self.on_lock_screen_changed, self.lock_screen.get());
    }
}

/// Stores `locks` and says whether they differ from the last ones, whichever source reported them.
pub(crate) fn replace_locks(cell: &Cell<KeyLocks>, locks: KeyLocks) -> bool {
    cell.replace(locks) != locks
}

impl Shared {
    /// Calls the locks callback if the locks changed.
    pub(crate) fn notify_locks(&self) {
        if !self.locks_changed.replace(false) {
            return;
        }
        if let Some(callback) = self.on_locks_changed.borrow_mut().as_mut() {
            callback();
        }
    }
}

/// How the windows draw.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Renderer {
    /// Slint's software renderer into `wl_shm` buffers; no GL driver loads.
    #[default]
    Software,
    /// FemtoVG over EGL, falling back to software where EGL fails.
    Gpu,
}

/// The GPU context, or `None` to draw in software when none can be had: a driver without OpenGL
/// ES 3, or none at all, still gets a shell. Logged, since software drawing costs more and a
/// packaging fault (no libEGL) shows here.
fn or_software<T>(context: Result<T, Error>) -> Option<T> {
    match context {
        Ok(context) => Some(context),
        Err(error) => {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "no usable GPU context, drawing in software"
            );
            None
        }
    }
}

/// The locked modifiers of the keyboard, as the compositor's keyboard state reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeyLocks {
    /// Caps Lock is on.
    pub caps_lock: bool,
    /// Num Lock is on.
    pub num_lock: bool,
}

/// Where the compositor's session lock is (`ext-session-lock-v1`), as far as this client knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LockState {
    /// No lock: none was asked for, or this client's lock ended.
    #[default]
    Unlocked,
    /// A lock was asked for and the compositor hasn't confirmed it yet: lock surfaces are being
    /// made and shown, and the session isn't locked until the compositor says so.
    Locking,
    /// The compositor confirmed the lock: it shows nothing but this client's lock surfaces.
    Locked,
    /// The compositor refused the lock without ever locking, as it does while another client
    /// holds one. The next [`Handle::lock_session`] tries again.
    Refused,
}

impl LockState {
    /// Whether this client holds the lock or is taking it: `Locking` or `Locked`.
    #[must_use]
    pub fn is_held(self) -> bool {
        matches!(self, Self::Locking | Self::Locked)
    }
}

/// What the lock windows have of the keyboard and the screen while the session is locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LockScreen {
    /// Another client has the keyboard: a lock surface lost it to a surface that isn't ours, which
    /// sway allows a layer surface that maps and an Xwayland window that asks for it. Typed
    /// text, a password included, goes to that client. The platform takes the keyboard back by
    /// making the lock surface again, a few times per lock; this is false once a lock surface
    /// has it.
    pub keyboard_elsewhere: bool,
    /// Every lock window has committed a frame to its lock surface since the lock began: what the
    /// compositor shows is the lock screen, not what was under it. The compositor says `locked`
    /// before that, which sway does as soon as the lock is made. It stays true until the lock ends.
    pub presented: bool,
}

/// An output (a monitor), by the name the compositor gives it.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    /// Its name, such as `DP-1`: what [`LayerConfig::output`] takes.
    pub name: String,
    /// Its scale: physical pixels per logical pixel, fractional where the compositor scales so
    /// (the current mode's width over the logical width); the integer `wl_output` scale where
    /// the compositor sends no logical size or the output has no mode.
    pub scale: f64,
    /// Its left edge in the compositor's logical space; where the compositor sends no logical
    /// position, the `wl_output` geometry's.
    pub x: i32,
    /// Its top edge in the compositor's logical space, likewise.
    pub y: i32,
    /// Its width in logical pixels; the current mode's width over the integer scale where the
    /// compositor sends no logical size, 0 without a mode.
    pub width: i32,
    /// Its height in logical pixels, likewise.
    pub height: i32,
}

enum Message {
    Invoke(Box<dyn FnOnce() + Send>),
    Quit,
}

struct Runtime {
    event_loop: EventLoop<'static, State>,
    state: State,
    shared: Rc<Shared>,
}

impl Runtime {
    fn run(&mut self) -> Result<(), Error> {
        self.state.quit = false;
        loop {
            // before Slint's change handlers: a handler for `Surface.keyboard-focused` turning true
            // must see the modifiers that came with the `enter`
            self.shared.notify_locks();
            update_slint(&mut self.state);
            self.shared.notify_outputs();
            self.shared.notify_zones();
            self.shared.notify_drag_ended();
            self.shared.notify_powered_off();
            self.shared.notify_lock();
            self.shared.notify_lock_screen();
            self.shared.notify_lock_activity();
            self.state.run_before_frame_hooks();
            self.state.process_requests();
            self.state.render();
            if self.state.quit {
                return Ok(());
            }
            let timeout = if self.state.wants_render() {
                Some(Duration::ZERO)
            } else {
                [
                    slint::platform::duration_until_next_timer_update(),
                    self.state.lock_retry_in(),
                    self.state.token_wait_in(),
                    self.state.key_repeat_in(),
                    self.state.transfers.next_deadline_in(Instant::now()),
                    self.state.drag_out_wait_in(),
                    self.state.resize_wait_in(),
                ]
                .into_iter()
                .flatten()
                .min()
            };
            self.event_loop
                .dispatch(timeout, &mut self.state)
                .map_err(Error::EventLoop)?;
            self.state.expire_tokens();
            self.state.expire_transfers();
            self.state.expire_drag_out();
            self.state.expire_resizes();
            self.state.settle_keyboard();
            self.state.repeat_held_key();
        }
    }
}

/// Runs Slint's timers, animations and change handlers for an iteration. Its animation clock
/// moves at most once a wake-up, where something may need the new time (`crate::clock`);
/// otherwise the due timers and the change handlers run alone, and the clock moves after all if
/// they gave a window something to draw.
fn update_slint(state: &mut State) {
    run_slint(state);
    // what Slint schedules for right now while it runs (a window's size follows a change of its
    // layout that way) comes before the frame, so the frame draws what that settled
    for _ in 0..ZERO_TIMER_PASSES {
        if slint::platform::duration_until_next_timer_update() != Some(Duration::ZERO) {
            break;
        }
        clock::run_due_timers();
        ChangeTracker::run_change_handlers();
    }
}

/// How often a loop iteration runs the timers that its timers made due; a timer that restarts
/// itself at once doesn't hold the loop.
const ZERO_TIMER_PASSES: usize = 8;

fn run_slint(state: &mut State) {
    let animating = state.animating();
    let timer_due = slint::platform::duration_until_next_timer_update() == Some(Duration::ZERO);
    let start = state.clock.start(animating, timer_due);
    if start == Start::Move {
        slint::platform::update_timers_and_animations();
        return;
    }
    if timer_due {
        clock::run_due_timers();
    }
    ChangeTracker::run_change_handlers();
    if start == Start::Still && state.wants_render() {
        slint::platform::update_timers_and_animations();
    }
}

/// The Slint platform on Wayland layer-shell.
///
/// Every Slint window becomes a layer surface when shown, placed by its [`LayerConfig`]
/// (set through [`Handle::set_layer`]) and sized by its layout's preferred size on every axis it
/// doesn't stretch along; [`Handle::set_toplevel`] makes it a window of the compositor's instead.
/// Hand it to Slint with [`slint::platform::set_platform`], then run
/// [`slint::run_event_loop_until_quit`] on the same thread. Not [`slint::run_event_loop`]: it ends
/// when the last window is hidden, which the compositor causes by closing the last surface, as it
/// does when that surface's output goes. UI thread only.
pub struct WaylandPlatform {
    shared: Rc<Shared>,
    proxy: channel::Sender<Message>,
    runtime: RefCell<Option<Runtime>>,
}

impl fmt::Debug for WaylandPlatform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaylandPlatform").finish_non_exhaustive()
    }
}

impl WaylandPlatform {
    /// Connects to the compositor `WAYLAND_DISPLAY` names and binds its globals. Windows draw in
    /// software unless `renderer` is [`Renderer::Gpu`] and EGL provides an OpenGL ES 3
    /// context with 8-bit RGBA and a stencil buffer.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] when there's no compositor to connect to, [`Error::Bind`] when it lacks
    /// `wl_compositor`, `wl_shm` or `wlr-layer-shell`, and [`Error::Globals`],
    /// [`Error::Roundtrip`] or [`Error::EventLoop`] when the setup fails.
    pub fn new(renderer: Renderer) -> Result<Self, Error> {
        let connection = Connection::connect_to_env().map_err(Error::Connect)?;
        let (globals, mut queue) =
            registry_queue_init::<State>(&connection).map_err(Error::Globals)?;
        let egl = if renderer == Renderer::Gpu {
            or_software(EglContext::new(&connection))
        } else {
            None
        };
        let shared = Rc::new(Shared {
            egl,
            context_losses: Cell::default(),
            requests: RefCell::default(),
            clipboard: RefCell::default(),
            input_serial: Cell::new(None),
            next_strip: Cell::new(0),
            windows: RefCell::default(),
            outputs: RefCell::default(),
            outputs_changed: Cell::new(false),
            powered_off: RefCell::default(),
            powered_off_changed: Cell::new(false),
            on_powered_off_changed: RefCell::default(),
            popups: Cell::new(false),
            on_outputs_changed: RefCell::default(),
            zone_sync: Cell::new(false),
            zones_applied: Cell::new(false),
            on_zones_applied: RefCell::default(),
            locks: Cell::default(),
            modifiers: Cell::default(),
            touch_typing: Cell::new(None),
            locks_changed: Cell::new(false),
            on_locks_changed: RefCell::default(),
            lock_supported: Cell::new(false),
            lock_window_kind: Cell::new(false),
            lock: Cell::default(),
            lock_changed: Cell::new(false),
            on_lock_changed: RefCell::default(),
            lock_screen: Cell::default(),
            lock_screen_changed: Cell::new(false),
            on_lock_screen_changed: RefCell::default(),
            lock_activity: Cell::new(false),
            last_lock_activity: Cell::new(None),
            on_lock_activity: RefCell::default(),
            drag_origins: RefCell::default(),
            dragging: RefCell::default(),
            drag_ended: Cell::new(false),
            on_drag_ended: RefCell::default(),
        });
        let event_loop = EventLoop::try_new().map_err(Error::EventLoop)?;
        let mut state = State::new(
            &globals,
            connection.clone(),
            queue.handle(),
            Rc::clone(&shared),
            event_loop.handle(),
        )?;
        shared.popups.set(state.has_popups());
        shared.lock_supported.set(state.has_session_lock());
        // outputs announce their names and scales in events: have them before a window shows
        queue.roundtrip(&mut state).map_err(Error::Roundtrip)?;

        // what `WaylandSource::insert` does, and the clock learns what arrived
        event_loop
            .handle()
            .insert_source(
                WaylandSource::new(connection, queue),
                |(), queue, state: &mut State| {
                    let events = queue.dispatch_pending(state)?;
                    state.clock.dispatched(events);
                    Ok(events)
                },
            )
            .map_err(|error| Error::EventLoop(error.error))?;
        let (proxy, messages) = channel::channel();
        event_loop
            .handle()
            .insert_source(messages, |event, (), state: &mut State| match event {
                channel::Event::Msg(Message::Invoke(function)) => {
                    if state.clock.event() {
                        clock::move_slint_clock();
                    }
                    function();
                }
                channel::Event::Msg(Message::Quit) => state.quit = true,
                channel::Event::Closed => {}
            })
            .map_err(|error| Error::EventLoop(error.error))?;

        let runtime = Runtime {
            event_loop,
            state,
            shared: Rc::clone(&shared),
        };
        Ok(Self {
            shared,
            proxy,
            runtime: RefCell::new(Some(runtime)),
        })
    }

    /// A handle to configure this platform's windows after Slint took the platform.
    pub fn handle(&self) -> Handle {
        Handle(Rc::clone(&self.shared))
    }
}

impl Platform for WaylandPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        let window = LayerWindow::new(Rc::clone(&self.shared))?;
        self.shared.register(&window);
        Ok(window)
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        let mut runtime = self
            .runtime
            .borrow_mut()
            .take()
            .ok_or_else(|| PlatformError::OtherError(Box::new(Error::AlreadyRunning)))?;
        let result = runtime.run();
        *self.runtime.borrow_mut() = Some(runtime);
        result.map_err(|error| PlatformError::OtherError(Box::new(error)))
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.proxy.clone())))
    }

    // Not while the session is locked: whoever sits at the locked machine could paste a
    // clipboard that holds the user's password into the unlock field.
    fn clipboard_text(&self, clipboard: SlintClipboard) -> Option<String> {
        if !matches!(clipboard, SlintClipboard::DefaultClipboard)
            || self.shared.lock.get().is_held()
        {
            return None;
        }
        self.shared.clipboard.borrow().as_ref()?.paste()
    }

    fn set_clipboard_text(&self, text: &str, clipboard: SlintClipboard) {
        if !matches!(clipboard, SlintClipboard::DefaultClipboard)
            || self.shared.lock.get().is_held()
        {
            return;
        }
        let Some(serial) = self.shared.input_serial.get() else {
            return;
        };
        if let Some(clipboard) = self.shared.clipboard.borrow_mut().as_mut() {
            clipboard.copy(text, serial);
        }
    }
}

struct Proxy(channel::Sender<Message>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), EventLoopError> {
        self.0
            .send(Message::Quit)
            .map_err(|_closed| EventLoopError::EventLoopTerminated)
    }

    fn invoke_from_event_loop(
        &self,
        event: Box<dyn FnOnce() + Send>,
    ) -> Result<(), EventLoopError> {
        self.0
            .send(Message::Invoke(event))
            .map_err(|_closed| EventLoopError::EventLoopTerminated)
    }
}

/// Configures the layer surfaces and toplevels of a [`WaylandPlatform`]'s windows and reports its
/// outputs. UI thread only.
#[derive(Clone)]
pub struct Handle(Rc<Shared>);

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handle").finish_non_exhaustive()
    }
}

impl Handle {
    /// The outputs the compositor has, in its order. Outputs without a name (protocols older
    /// than `wl_output` 4 and no `xdg-output`) are left out: a surface can't be put on them.
    pub fn outputs(&self) -> Vec<Output> {
        self.0.outputs.borrow().clone()
    }

    /// Calls `callback` whenever the outputs change: added, removed, renamed, and after the
    /// compositor closed a surface, which it does to the surfaces on an output that goes; their
    /// windows are hidden by then. The first call comes when the event loop starts, if an output
    /// exists, so windows per output can be made in one place. Replaces an earlier callback.
    ///
    /// It runs on the UI thread from the event loop, and may create, show and drop windows.
    pub fn on_outputs_changed(&self, callback: impl FnMut() + 'static) {
        *self.0.on_outputs_changed.borrow_mut() = Some(Box::new(callback));
    }

    /// Sets the callback for a change of the exclusive zone of one of this platform's layer
    /// surfaces: it runs once the compositor has processed the surface's new zone (a surface
    /// mapped with a zone, a changed zone, or a surface with a zone going away), which is when
    /// the compositor's own picture of the usable area has changed. Compositors that send no event
    /// for it (sway) need to be asked to look again then. Replaces an earlier callback.
    ///
    /// It runs on the UI thread from the event loop.
    pub fn on_exclusive_zones_applied(&self, callback: impl FnMut() + 'static) {
        *self.0.on_zones_applied.borrow_mut() = Some(Box::new(callback));
    }

    /// Whether `window` has a drag out of it asked for, under way, or waiting for its target to say
    /// it is done: the window holds while it does, since a drag whose window went has nothing to
    /// report to. A popup's drag is its root window's.
    #[must_use]
    pub fn drag_holds(&self, window: &slint::Window) -> bool {
        let Ok(window) = self.ours(window) else {
            return false;
        };
        self.0
            .dragging
            .borrow()
            .as_ref()
            .is_some_and(|dragging| dragging.ptr_eq(&Rc::downgrade(&window)))
    }

    /// Calls `callback` when a drag out of a window ended, whichever way: dropped and finished,
    /// cancelled, or timed out. It runs on the UI thread from the event loop. Replaces an earlier
    /// callback.
    pub fn on_drag_ended(&self, callback: impl FnMut() + 'static) {
        *self.0.on_drag_ended.borrow_mut() = Some(Box::new(callback));
    }

    /// Ends the drag out of a window that is asked for or under way, as a cancel: its `DragArea`
    /// is told it was cancelled if its window is still there. It happens in the next event-loop
    /// iteration, before the requests made after it.
    pub fn cancel_drag(&self) {
        if self.0.dragging.borrow().is_some() {
            self.0.requests.borrow_mut().push(Request::CancelDrag);
        }
    }

    /// The names of the outputs the compositor has powered off (DPMS), sorted: empty without
    /// `wlr-output-power-management`, and for an output another client holds the power object of.
    pub fn powered_off_outputs(&self) -> Vec<String> {
        self.0.powered_off.borrow().clone()
    }

    /// Calls `callback` when [`Self::powered_off_outputs`] changes, from the event loop on the UI
    /// thread; not at start unless an output is off already. Replaces an earlier callback.
    pub fn on_powered_off_changed(&self, callback: impl FnMut() + 'static) {
        *self.0.on_powered_off_changed.borrow_mut() = Some(Box::new(callback));
    }

    /// The locked modifiers last reported, by the keyboard of a window or [`Self::set_locks`]:
    /// none until the first window has the keyboard or a keyboard's LEDs are read.
    pub fn locks(&self) -> KeyLocks {
        self.0.locks.get()
    }

    /// Sets the locked modifiers from another source than the compositor's keyboard (the
    /// keyboards' LEDs), and returns whether they changed. The latest report of either source
    /// stands. It doesn't call the [`on_locks_changed`](Self::on_locks_changed) callback: the
    /// caller tells the windows.
    pub fn set_locks(&self, locks: KeyLocks) -> bool {
        replace_locks(&self.0.locks, locks)
    }

    /// The modifiers held while a window of this platform has the keyboard, as the compositor
    /// reports them to that window; none while no window of it has the keyboard.
    pub fn modifiers(&self) -> KeyModifiers {
        self.0.modifiers.get()
    }

    /// The kind of text field the user types into by touch: a finger lifted on a window of this
    /// platform whose focused element is a text field, and since then no key came from the seat's
    /// keyboard, no pointer button was pressed, and the field and its window still have the focus.
    /// `None` otherwise. Keys the shell sends itself don't count as a keyboard.
    pub fn touch_typing(&self) -> Option<InputKind> {
        self.0.touch_typing.get()
    }

    /// Calls `callback` whenever Caps Lock or Num Lock turn on or off, the held modifiers change
    /// (reported to whichever window has the keyboard), or [`Handle::touch_typing`] changes.
    /// Replaces an earlier callback.
    ///
    /// It runs on the UI thread from the event loop.
    pub fn on_locks_changed(&self, callback: impl FnMut() + 'static) {
        *self.0.on_locks_changed.borrow_mut() = Some(Box::new(callback));
    }

    /// Whether the compositor can lock the session (`ext-session-lock-v1`).
    pub fn lock_supported(&self) -> bool {
        self.0.lock_supported.get()
    }

    /// Where the session lock is now.
    pub fn lock_state(&self) -> LockState {
        self.0.lock.get()
    }

    /// Calls `callback` with the new [`lock_state`](Self::lock_state) whenever it changes (changes
    /// between two iterations of the event loop arrive as the last one), until it returns
    /// [`ControlFlow::Break`]: a watcher that went (a stopped service's run) breaks at the next
    /// call and is dropped. Adds to the callbacks there are: the framework and a service both
    /// listen.
    ///
    /// It runs on the UI thread from the event loop, and may call
    /// [`lock_session`](Self::lock_session) and [`unlock_session`](Self::unlock_session).
    pub fn watch_lock(&self, callback: impl FnMut(LockState) -> ControlFlow<()> + 'static) {
        self.0.on_lock_changed.borrow_mut().push(Box::new(callback));
    }

    /// Calls `callback` with the new [`LockScreen`] whenever it changes, from the event loop on
    /// the UI thread, until it returns [`ControlFlow::Break`] (see [`watch_lock`](Self::watch_lock)).
    /// It is `LockScreen::default()` while no lock is held.
    pub fn watch_lock_screen(&self, callback: impl FnMut(LockScreen) -> ControlFlow<()> + 'static) {
        self.0
            .on_lock_screen_changed
            .borrow_mut()
            .push(Box::new(callback));
    }

    /// Calls `callback` when a key, pointer or touch event reaches a lock window while the session
    /// is locking or locked, from the event loop on the UI thread: at most twice a second, until it
    /// returns [`ControlFlow::Break`] (see [`watch_lock`](Self::watch_lock)).
    pub fn watch_lock_activity(&self, mut callback: impl FnMut() -> ControlFlow<()> + 'static) {
        self.0
            .on_lock_activity
            .borrow_mut()
            .push(Box::new(move |()| callback()));
    }

    /// Makes `window` the lock window of `output`: instead of a layer surface it gets the
    /// output's lock surface, which the compositor sizes (the window's layer config, input
    /// region and idle inhibition don't apply), and only while the session is locked. Show it as
    /// any window; it's put on screen once [`lock_session`](Self::lock_session) started a lock,
    /// at once if one runs, and taken off when the lock ends. Do it before showing the window.
    /// Popups of a lock window are drawn inside it: lock surfaces can't have `xdg_popup`s.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn set_lock_output(&self, window: &slint::Window, output: &str) -> Result<(), Error> {
        self.ours(window)?.set_lock_output(output.to_owned());
        Ok(())
    }

    /// Asks the compositor to lock the session, and puts the lock windows
    /// ([`set_lock_output`](Self::set_lock_output)) that are shown on their outputs. The result
    /// comes as [`LockState`]: `Locked` once the compositor has blanked everything but them, or
    /// `Refused`. Does nothing while a lock is asked for or held.
    ///
    /// With no output there is no lock window, and the lock is still made: the compositor
    /// confirms it at once and blanks every output that appears until a lock surface covers it,
    /// which a lock window gets when its output comes back. So a lock is refused only when no
    /// window is a lock window and the config has no kind of lock window
    /// ([`set_lock_window_kind`](Self::set_lock_window_kind)): then nothing could ever unlock it.
    ///
    /// # Errors
    ///
    /// [`Error::LockUnsupported`] when the compositor lacks `ext-session-lock-v1`, and
    /// [`Error::NoLockWindow`] when no window is a lock window and the config has no kind of one.
    pub fn lock_session(&self) -> Result<(), Error> {
        if !self.0.lock_supported.get() {
            return Err(Error::LockUnsupported);
        }
        let has_window = self
            .0
            .windows
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .any(|window| window.lock_output().is_some());
        if !has_window && !self.0.lock_window_kind.get() {
            return Err(Error::NoLockWindow);
        }
        self.0.requests.borrow_mut().push(Request::LockSession);
        Ok(())
    }

    /// Tells whether the config has a kind of lock window, whether or not a window of it exists
    /// now (a kind per output has none while no output does). A lock is refused without one.
    pub fn set_lock_window_kind(&self, present: bool) {
        self.0.lock_window_kind.set(present);
    }

    /// Unlocks the session, which the caller does only once the user is authenticated: the
    /// lock windows' surfaces go, and the compositor shows the session again. While the lock is
    /// still being confirmed, it's unlocked when it is. Does nothing without a lock.
    pub fn unlock_session(&self) {
        self.0.requests.borrow_mut().push(Request::UnlockSession);
    }

    /// Sets where `window`'s layer surface appears. A hidden window uses the config when it's
    /// shown. A shown one moves in the next event-loop iteration: its surface changes layer,
    /// anchors, margins, exclusive zone and keyboard interactivity in place, and is replaced only
    /// when the namespace or the output changes (or the layer, where the compositor's layer shell
    /// is older than version 2). The same config again changes nothing.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn set_layer(&self, window: &slint::Window, config: LayerConfig) -> Result<(), Error> {
        self.ours(window)?.set_config(config);
        Ok(())
    }

    /// Makes `window` a toplevel, a window of the compositor's (`xdg_toplevel`), instead of a layer
    /// surface: the compositor places it, focuses it and decides what frame it gets, within what
    /// `config` and the content's layout ask for. Its title, minimum and maximum size are Slint's
    /// (the `Window`'s `title` and layout constraints), told to the compositor before the window
    /// maps and again when they change. A hidden window takes the role when it is shown; one that
    /// is shown changes in the next event-loop iteration, in place unless it was a layer surface.
    /// [`set_layer`](Self::set_layer) makes it a layer surface again. Do it before showing the
    /// window. A popup of a toplevel is an `xdg_popup` of it, as for a layer surface; a close
    /// request from the compositor reaches Slint as `WindowEvent::CloseRequested`.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform, and
    /// [`Error::ToplevelUnsupported`] when the compositor has no `xdg_wm_base`.
    pub fn set_toplevel(
        &self,
        window: &slint::Window,
        config: ToplevelConfig,
    ) -> Result<(), Error> {
        let ours = self.ours(window)?;
        if !self.0.popups.get() {
            return Err(Error::ToplevelUnsupported);
        }
        ours.set_toplevel(config);
        Ok(())
    }

    /// Sets the parts of `window` that take pointer input, as rectangles in logical pixels from
    /// its top-left corner; clicks elsewhere go to what's below. `None`, the default, is the whole
    /// window, an empty list none of it. A shown window changes in the next event-loop iteration;
    /// the region stays through hiding, showing and scale changes.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn set_input_region(
        &self,
        window: &slint::Window,
        region: Option<Vec<Rect>>,
    ) -> Result<(), Error> {
        self.ours(window)?.set_input_region(region);
        Ok(())
    }

    /// Sets the parts of `window`, or of a popup of it, whose background the compositor blurs, as
    /// rounded rectangles in logical pixels from its top-left corner; an empty list removes the
    /// blur. A change made by a [`before_frame`](Self::before_frame) hook is committed with that
    /// frame; the regions stay through hiding, showing and scale changes. Without
    /// `ext_background_effect_manager_v1` they do nothing.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn set_blur_regions(
        &self,
        window: &slint::Window,
        regions: Vec<BlurRegion>,
    ) -> Result<(), Error> {
        self.ours_or_popup(window)?.set_blur_regions(regions);
        Ok(())
    }

    /// Calls `hook` with `true` when the compositor can blur `window`'s background and with
    /// `false` when it can't any more, or the window hides. Replaces an earlier hook. UI thread
    /// only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn on_blur_active(
        &self,
        window: &slint::Window,
        hook: impl Fn(bool) + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.set_on_blur_active(Rc::new(hook));
        Ok(())
    }

    /// Makes a transparent layer surface that senses the pointer along the edge of a hidden window
    /// placed by `window`, and calls `on_reveal` when the pointer enters it or a finger goes down
    /// on it. `None` when `window` has no edge ([`Anchor::edge`](crate::Anchor::edge)).
    ///
    /// The strip has the window's layer, anchors and output, and sits on the output's edge itself
    /// (the window's margin from that edge left out, its margins along it kept). It is `thickness`
    /// logical pixels deep and `extent` long along the edge where the anchors leave that to the
    /// window, the whole output side where they stretch it. It takes the pointer and touch, never
    /// the keyboard, and reserves nothing. `on_reveal` runs on the UI thread, from the event loop.
    /// The strip exists until the returned guard is dropped; its surface is made and removed in
    /// the next event-loop iteration.
    pub fn reveal_strip(
        &self,
        window: &LayerConfig,
        extent: u32,
        thickness: u32,
        on_reveal: impl Fn() + 'static,
    ) -> Option<RevealStrip> {
        let edge = window.anchor.edge()?;
        let id = self.0.next_strip.get();
        self.0.next_strip.set(id.wrapping_add(1));
        self.0
            .requests
            .borrow_mut()
            .push(Request::AddStrip(StripSpec {
                id,
                config: strip_config(window, edge),
                requested: strip_size(window.anchor, edge, extent, thickness),
                on_reveal: Rc::new(on_reveal),
            }));
        Some(RevealStrip {
            id,
            shared: Rc::clone(&self.0),
        })
    }

    /// Keeps the session from going idle (screen blanking, locking) while `window` is shown,
    /// through `zwp_idle_inhibit_manager_v1`; `false`, the default, lets it idle again. It stays
    /// set through hiding and showing. Compositors without the protocol go idle anyway, which is
    /// logged when a window asks.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn set_idle_inhibit(&self, window: &slint::Window, inhibit: bool) -> Result<(), Error> {
        self.ours(window)?.set_idle_inhibit(inhibit);
        Ok(())
    }

    /// Asks the compositor for an xdg-activation token for `window`, and calls `done` with it
    /// from the event loop: with `None` when the compositor has no xdg-activation or doesn't
    /// answer within 200 ms. A launcher gives the token to the application it starts, which the
    /// compositor then places where the user is (sway: on the focused workspace), and a
    /// notification server to the application of a notification the user clicked, which raises
    /// its window with it.
    ///
    /// The request carries the seat and serial of the window's last click, key press or touch
    /// while it is fresh, and the surface it went to; without one (a call from a timer or from
    /// outside) the token is still good for placing a new window. `done` gets `None` at once
    /// for a window that doesn't belong to this platform.
    pub fn request_activation_token(
        &self,
        window: &slint::Window,
        done: impl FnOnce(Option<String>) + 'static,
    ) {
        match self.ours(window) {
            Ok(ours) => ours.request_activation_token(Box::new(done)),
            Err(_) => done(None),
        }
    }

    /// Shows `hook` every key press and release and every pointer motion (an enter is not one) in
    /// `window` and its popups before Slint gets them, whether the key comes from the keyboard (a
    /// held key's repeats included), [`send_key`](Self::send_key) or a controller; one the hook
    /// takes (it returns `true`) never reaches Slint. A window without a hook pays one check per
    /// event. The hook runs on the UI thread inside the event dispatch, as Slint's own handlers
    /// do, and replaces an earlier one.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn set_input_hook(
        &self,
        window: &slint::Window,
        hook: impl Fn(&slint::Window, crate::InputEvent<'_>) -> bool + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.set_input_hook(Rc::new(hook));
        Ok(())
    }

    /// Sends the key `text` (a [`slint::platform::Key`] as text, or typed text) with `modifiers`,
    /// pressed and released as `action` says, to the window of the shell that has the keyboard,
    /// the popup opened last over it if there is one; while none has it, to `fallback` if given,
    /// else nowhere. It arrives in the next event-loop iteration, as a key from the keyboard does,
    /// and reaches no other client.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `fallback` doesn't belong to this platform.
    pub fn send_key(
        &self,
        fallback: Option<&slint::Window>,
        text: SharedString,
        modifiers: KeyModifiers,
        action: KeyAction,
    ) -> Result<(), Error> {
        let from = match fallback {
            Some(window) => Rc::downgrade(&self.ours(window)?),
            None => Weak::new(),
        };
        self.0.requests.borrow_mut().push(Request::Key {
            from,
            except: Vec::new(),
            text,
            modifiers,
            action,
        });
        Ok(())
    }

    /// Puts a finger down and lifts it at `position` (logical pixels) in `window`, as the seat's
    /// touch would, for tests: headless compositors have no touch device. It happens in the next
    /// event-loop iteration.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn tap(&self, window: &slint::Window, position: (f64, f64)) -> Result<(), Error> {
        let window = Rc::downgrade(&self.ours(window)?);
        self.0
            .requests
            .borrow_mut()
            .push(Request::Tap { window, position });
        Ok(())
    }

    /// Ends [`touch_typing`](Self::touch_typing) until the next touch that would start it, as an
    /// on-screen keyboard's hide key does; nothing changes while it is off. It happens in the next
    /// event-loop iteration.
    pub fn dismiss_touch_typing(&self) {
        self.0
            .requests
            .borrow_mut()
            .push(Request::DismissTouchTyping);
    }

    /// Sends the key `text` to the window of the shell that has the keyboard, unless that is one of
    /// `except` or a popup of one, and to nobody while none has it. Like
    /// [`send_key`](Self::send_key) otherwise, with no modifiers.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when a window of `except` doesn't belong to this platform.
    pub fn send_key_except(
        &self,
        except: &[&slint::Window],
        text: SharedString,
    ) -> Result<(), Error> {
        let except = except
            .iter()
            .map(|window| Ok(Rc::downgrade(&self.ours(window)?)))
            .collect::<Result<_, Error>>()?;
        self.0.requests.borrow_mut().push(Request::Key {
            from: Weak::new(),
            except,
            text,
            modifiers: KeyModifiers::default(),
            action: KeyAction::Tap,
        });
        Ok(())
    }

    /// What `window`'s renderer did since the window was created: frames drawn, the time of the
    /// render calls, and frames in the last minute. Plain counters, read here. `None` when
    /// `window` doesn't belong to this platform. Popups are not counted with their owner.
    pub fn frame_stats(&self, window: &slint::Window) -> Option<FrameStats> {
        self.ours(window).ok().map(|ours| ours.frame_stats())
    }

    /// Runs `hook` once, when `window`'s first frame is committed to the compositor, with either
    /// renderer. Never runs for a window that already drew. UI thread only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn on_first_frame(
        &self,
        window: &slint::Window,
        hook: impl FnOnce() + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.set_on_first_frame(Box::new(hook));
        Ok(())
    }

    /// Calls `hook` before every frame `window` is about to draw, with the Slint window the
    /// frame is for: `window` itself or one of its popups. It runs in the event loop ahead of the
    /// frame's requests and render, so what it sets ([`set_blur_regions`](Self::set_blur_regions))
    /// is committed with that frame. A window without a hook pays one check per frame. Replaces
    /// an earlier hook. UI thread only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn before_frame(
        &self,
        window: &slint::Window,
        hook: impl Fn(&slint::Window) + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.set_before_frame(Rc::new(hook));
        Ok(())
    }

    /// Like [`after_presented`](Self::after_presented), at the frame's commit rather than its
    /// presentation: a frame sooner, while the compositor still shows the one before.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn after_committed(
        &self,
        window: &slint::Window,
        hook: impl FnOnce(Presentation) + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.add_after_committed(Box::new(hook));
        Ok(())
    }

    /// Runs `hook` once, after the next frame `window` commits to the compositor, with either
    /// renderer: at once if that frame is the one being committed. A frame of one of its popups
    /// counts too. Costs nothing for a window nobody waits on. UI thread only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn after_next_frame(
        &self,
        window: &slint::Window,
        hook: impl FnOnce() + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.add_after_next_frame(Box::new(hook));
        Ok(())
    }

    /// Runs `hook` once a frame that `window` draws from now on is presented on an output, which
    /// the compositor reports through `wp_presentation`. The frame's callback, which compositors
    /// send a surface they show and hold back from one they don't, stands in without the protocol
    /// and for a frame without damage, which compositors don't present. The window is asked for
    /// such a frame, so one whose content doesn't change draws it anyway; one that isn't shown
    /// draws it when shown. Following frames costs nothing for a window nobody waits on.
    ///
    /// `hook` gets [`Presentation::Presented`] then, or [`Presentation::Discarded`] when the
    /// window's surface goes before such a frame was presented: the window was hidden, the
    /// compositor closed the surface (its output went), or it got a new surface; a caller still
    /// waiting asks again. Nothing else ends the wait, no timer either:
    ///
    /// - **No output, or the window's outputs powered off:** nothing is presented, and the hook
    ///   waits until an output shows the window.
    /// - **Another client's session lock:** the compositor shows nothing but that client's lock
    ///   surfaces (`ext-session-lock-v1`), and the hook waits for the lock to end. So it does for
    ///   a window that isn't a lock window during this platform's own lock.
    ///
    /// A hook of a window that is dropped is dropped unrun. UI thread only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn after_presented(
        &self,
        window: &slint::Window,
        hook: impl FnOnce(Presentation) + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.add_after_presented(Box::new(hook));
        Ok(())
    }

    /// Calls `hook` with `true` when `window` gets the keyboard (`wl_keyboard.enter` on its
    /// surface) and with `false` when it stops having it: a hide, another surface taking it, or the
    /// seat losing its keyboard. A keyboard that leaves and enters the same window in one batch of
    /// events (sway does when focus changes behind an exclusive layer surface) tells nothing.
    /// Replaces an earlier hook. UI thread only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn on_keyboard(
        &self,
        window: &slint::Window,
        hook: impl Fn(bool) + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.set_on_keyboard(Rc::new(hook));
        Ok(())
    }

    /// Calls `hook` when an Escape press reaches `window` (not a popup of it) and no element
    /// accepts it: no key handler returned `accept` and no text field took it. Replaces an
    /// earlier hook. UI thread only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn on_unhandled_escape(
        &self,
        window: &slint::Window,
        hook: impl Fn() + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.set_on_unhandled_escape(Rc::new(hook));
        Ok(())
    }

    /// Calls `hook` with `true` when the pointer comes over `window` or one of its popups
    /// (`wl_pointer.enter` on their surfaces) and with `false` when it leaves them all, or the
    /// window hides, or the session locks and `window` isn't a lock window. A move from the
    /// window into its popup, or back, tells nothing; touch tells nothing. Replaces an earlier
    /// hook. UI thread only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn on_pointer_over(
        &self,
        window: &slint::Window,
        hook: impl Fn(bool) + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.set_on_pointer_over(Rc::new(hook));
        Ok(())
    }

    /// Calls `hook` with the source of each scroll event in `window` and its popups, and whether
    /// it ends the gesture, just before Slint gets the event. A frame that only ends a gesture
    /// still dispatches a scroll of no distance. Replaces an earlier hook. UI thread only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn on_scroll(
        &self,
        window: &slint::Window,
        hook: impl Fn(crate::Scroll) + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.set_on_scroll(Rc::new(hook));
        Ok(())
    }

    /// Calls `hook` with the output `window`'s surface was last entered on (`wl_surface.enter`),
    /// when it enters one, when that output's data changes, and when a leave makes an earlier
    /// output the last entered. A surface that leaves its only output tells nothing: the hook's
    /// last output stands until the next enter. A window whose surface is gone (hidden) tells
    /// `None`, since a later show may map it on another output. A window on two outputs reports
    /// the one entered last. Replaces an earlier hook. UI thread only.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownWindow`] when `window` doesn't belong to this platform.
    pub fn on_output(
        &self,
        window: &slint::Window,
        hook: impl Fn(Option<Output>) + 'static,
    ) -> Result<(), Error> {
        self.ours(window)?.set_on_output(Rc::new(hook));
        Ok(())
    }

    /// Where the pointer is over `window` or one of its popups, in the window's logical pixels, as
    /// of the last pointer event; `None` while it is elsewhere, and when `window` doesn't belong
    /// to this platform.
    pub fn pointer(&self, window: &slint::Window) -> Option<(f64, f64)> {
        let ours = self.ours(window).ok()?;
        if let Some(at) = ours.pointer() {
            return Some(at);
        }
        let windows = self.0.windows.borrow();
        windows.iter().filter_map(Weak::upgrade).find_map(|popup| {
            let ((x, y), root) = popup.popup_origin_in_root()?;
            let (across, down) = popup.pointer()?;
            Rc::ptr_eq(&root, &ours).then(|| (across + f64::from(x), down + f64::from(y)))
        })
    }

    /// Where the popup `window` is, in logical pixels of the layer surface or toplevel it hangs
    /// from, through the popups it is nested in: the position the compositor configured, which
    /// may differ from the one the config asked for (it flips and slides popups), and Slint's
    /// until the first configure. `None` when `window` isn't a popup of this platform.
    pub fn popup_origin(&self, window: &slint::Window) -> Option<(i32, i32)> {
        let ours = self.find(window)?;
        ours.popup_origin_in_root().map(|(origin, _)| origin)
    }

    /// Whether `window` has the keyboard now, as [`on_keyboard`](Self::on_keyboard) last told;
    /// `false` when `window` doesn't belong to this platform.
    pub fn has_keyboard(&self, window: &slint::Window) -> bool {
        self.ours(window).is_ok_and(|ours| ours.has_keyboard())
    }

    /// Whether `window` draws with the software renderer: [`Renderer::Gpu`] wasn't chosen, or the
    /// GPU context was lost or couldn't be made. `false` when `window` doesn't belong
    /// to this platform.
    pub fn is_software_rendering(&self, window: &slint::Window) -> bool {
        self.ours(window).is_ok_and(|ours| ours.is_software())
    }

    /// Makes the next frame fail as after a lost GPU context, to test the recovery: with
    /// `recoverable` a new context can be made, otherwise the windows fall back to software.
    /// Does nothing under the software renderer.
    #[doc(hidden)]
    pub fn inject_context_loss(&self, recoverable: bool) {
        if let Some(context) = &self.0.egl {
            context.inject_loss(recoverable);
        }
    }

    /// How many shader programs the windows' GL context has linked, for tests: the windows share
    /// one set that a draw links when it first needs it. 0 under the software renderer.
    #[doc(hidden)]
    pub fn linked_gl_programs(&self) -> usize {
        self.0
            .egl
            .as_ref()
            .map_or(0, |context| context.program_count())
    }

    /// Whether `window`'s renderer holds its GPU state, for tests: a window releases it when
    /// hidden and builds it again when shown. `false` under the software renderer and for a window
    /// that doesn't belong to this platform.
    #[doc(hidden)]
    pub fn holds_gpu_state(&self, window: &slint::Window) -> bool {
        self.ours(window).is_ok_and(|ours| ours.holds_gpu_state())
    }

    /// How many share groups keep shader programs, for tests: one while the windows draw on one
    /// context, however many contexts they went through.
    #[doc(hidden)]
    pub fn gl_share_groups(&self) -> usize {
        i_slint_renderer_femtovg::opengl::share_groups()
    }

    fn find(&self, window: &slint::Window) -> Option<Rc<LayerWindow>> {
        self.0
            .windows
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|ours| std::ptr::eq(ours.window(), window))
    }

    fn ours(&self, window: &slint::Window) -> Result<Rc<LayerWindow>, Error> {
        self.lookup(window, false)
    }

    /// Like [`ours`](Self::ours), and a popup of a window of this platform too.
    fn ours_or_popup(&self, window: &slint::Window) -> Result<Rc<LayerWindow>, Error> {
        self.lookup(window, true)
    }

    fn lookup(&self, window: &slint::Window, popups: bool) -> Result<Rc<LayerWindow>, Error> {
        self.0
            .windows
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|ours| (popups || ours.popup().is_none()) && std::ptr::eq(ours.window(), window))
            .ok_or(Error::UnknownWindow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latest_report_of_either_source_stands() {
        let cell = Cell::new(KeyLocks::default());
        let caps = KeyLocks {
            caps_lock: true,
            num_lock: false,
        };
        assert!(replace_locks(&cell, caps), "the LEDs say on");
        assert!(!replace_locks(&cell, caps), "the compositor agrees");
        assert!(
            replace_locks(&cell, KeyLocks::default()),
            "the compositor says off"
        );
        assert_eq!(cell.get(), KeyLocks::default());
    }

    #[test]
    fn no_gpu_context_at_startup_draws_in_software() {
        assert_eq!(or_software::<u8>(Err(Error::NoEglConfig)), None);
        assert_eq!(or_software(Ok(1)), Some(1));
    }

    /// A watch that reports into `seen` until its receiver is gone, as a service's run does.
    fn reporting(seen: std::sync::mpsc::Sender<u8>) -> Watch<u8> {
        Box::new(move |value| {
            if seen.send(value).is_ok() {
                ControlFlow::Continue(())
            } else {
                ControlFlow::Break(())
            }
        })
    }

    #[test]
    fn a_restarted_watcher_leaves_one_watch() {
        let slot = RefCell::new(Vec::new());
        let (first, first_seen) = std::sync::mpsc::channel();
        slot.borrow_mut().push(reporting(first));
        notify_watches(&slot, 1);
        assert_eq!(first_seen.try_recv(), Ok(1));
        // the run ends and the next one watches again
        drop(first_seen);
        let (second, second_seen) = std::sync::mpsc::channel();
        slot.borrow_mut().push(reporting(second));
        notify_watches(&slot, 2);
        assert_eq!(slot.borrow().len(), 1, "the ended run's watch is gone");
        notify_watches(&slot, 3);
        assert_eq!(second_seen.try_iter().collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn a_watch_added_by_a_watch_is_kept() {
        let slot = Rc::new(RefCell::new(Vec::<Watch<u8>>::new()));
        let (added, seen) = std::sync::mpsc::channel();
        let adding = Rc::downgrade(&slot);
        let mut added = Some(added);
        slot.borrow_mut().push(Box::new(move |_| {
            if let (Some(slot), Some(added)) = (adding.upgrade(), added.take()) {
                slot.borrow_mut().push(reporting(added));
            }
            ControlFlow::Continue(())
        }));
        notify_watches(&slot, 1);
        notify_watches(&slot, 2);
        assert_eq!(slot.borrow().len(), 2);
        assert_eq!(seen.try_iter().collect::<Vec<_>>(), [2]);
    }
}
