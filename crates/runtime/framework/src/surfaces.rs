//! The config's windows on screen: one on every output for `per-output` windows, following outputs
//! as they come and go, and one for the others; windows that `starts_hidden` exist
//! hidden until shown by namespace. Each gets the settings before its first frame.
//!
//! Independent of how the config was compiled: windows come through [`WindowKind`] and
//! [`ShellWindow`], which the runtime implements. It doesn't decide when a config loads or
//! reloads; the runtime does.

use std::{
    any::Any,
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use atria_wayland::{
    Decorations, Edge, Handle, InputKind, KeyLocks, KeyModifiers, KeyboardInteractivity,
    LayerConfig, Output, RevealStrip, ToplevelConfig,
};
use slint::PlatformError;
use tracing::{debug, error, info, warn};

use atria_ipc::{
    self as ipc, ErrorCode, Frames, Handler, Instances, Listing, PointerAt, Refusal, Window,
    WindowStats,
};

use atria_core::{Diagnostic, Severity};

use crate::Settings;

/// What kind of surface a window is on screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WindowRole {
    /// A layer surface (`LayerWindow`).
    #[default]
    Layer,
    /// The output's lock surface (`LockWindow`): one per output, shown only while the session is
    /// locked. `Placement::layer`, `input` and `inhibit_idle` don't apply, and `per_output` is
    /// true.
    Lock,
    /// A window of the compositor's (`NormalWindow`, an `xdg_toplevel`): the compositor places and
    /// focuses it. `Placement::layer` carries only the namespace, which is its app id; the layer,
    /// anchors, margins, exclusive zone, keyboard mode and `per_output` don't apply.
    Normal {
        /// A fixed size at the content's preferred one, which tiling compositors float and centre.
        floating: bool,
        /// Who draws its title bar and border.
        decorations: Decorations,
    },
    /// Logic that belongs to no window (`Logic`): an instance of the config that follows service
    /// updates and holds handlers and timers, and never maps. It counts, so what it reads, asks
    /// and places keeps services working, and `show`, `hide` and `toggle` don't reach it.
    Logic,
}

/// Where a window appears, and how it takes input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// Its layer surface. `output` is the output the config names (`LayerWindow.output`), which
    /// limits a `per_output` window to that one; the platform sets it per window otherwise.
    pub layer: LayerConfig,
    /// One window on every output, each shown and hidden on its own.
    pub per_output: bool,
    /// Whether it exists hidden until shown, instead of being shown when the config loads.
    pub starts_hidden: bool,
    /// The parts that take pointer input.
    pub input: Input,
    /// Whether it keeps the screen from blanking while shown.
    pub inhibit_idle: bool,
    /// How long it stays mapped after it is asked to hide, so that its exit animation can play
    /// (`LayerWindow.linger`); zero unmaps it at once.
    pub linger: Duration,
    /// How long after its last show it hides itself, as a hide does (`LayerWindow.hide-after`);
    /// zero never.
    pub hide_after: Duration,
    /// The thickness of the strip along the window's edge that shows it while hidden, in logical
    /// pixels (`LayerWindow.reveal-edge`); zero for none.
    pub reveal_edge: u32,
    /// The name of the windows that exclude one another: showing one hides the other shown
    /// windows of the group (`LayerWindow.group`); empty for none.
    pub group: String,
    /// Which kind of surface it is.
    pub role: WindowRole,
}

impl Placement {
    /// Whether it is a lock window.
    #[must_use]
    pub const fn is_lock(&self) -> bool {
        matches!(self.role, WindowRole::Lock)
    }

    /// Whether it counts while the session is locked: a lock window or a `Logic` window.
    #[must_use]
    pub const fn counts_while_locked(&self) -> bool {
        matches!(self.role, WindowRole::Lock | WindowRole::Logic)
    }

    /// Whether it hears an event while the session is locked: a lock window, and a `Logic`
    /// window unless the event is `input`, someone's key or button at a device.
    #[must_use]
    pub const fn hears_while_locked(&self, input: bool) -> bool {
        if input {
            self.is_lock()
        } else {
            self.counts_while_locked()
        }
    }

    /// Whether it is a normal window.
    #[must_use]
    pub const fn is_normal(&self) -> bool {
        matches!(self.role, WindowRole::Normal { .. })
    }

    /// Whether `other` asks for the same surface, input region and idle inhibition: what placing
    /// a shown window applies. `starts_hidden`, `per_output`, `linger` and `hide_after` are read when
    /// the window is created, shown or hidden, so a change of them places nothing again.
    fn same_surface(&self, other: &Self) -> bool {
        self.layer == other.layer
            && self.input == other.input
            && self.inhibit_idle == other.inhibit_idle
            && self.role == other.role
    }
}

/// The parts of a window that take pointer input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    /// Every part.
    All,
    /// No part.
    None,
    /// The window's `InputRegion` elements, which the window sets itself before each frame; none
    /// until it does.
    Elements,
}

/// One window of the config, created by its [`WindowKind`].
pub trait ShellWindow {
    /// Its Slint window.
    fn window(&self) -> &slint::Window;
    /// Where it appears now: its declaration as its bindings evaluate after the settings
    /// and output arrived.
    fn placement(&self) -> Placement;
    /// Tells a per-output window the output it's on, for the config's `Output`; called again when
    /// the output's scale or geometry changes.
    fn set_output(&self, output: &Output);
    /// Tells the window whether it counts as shown, for the config's `Surface.shown` and for
    /// demand. Called before each show (`false` while its output is off or the session is locked),
    /// with `false` at each hide, and again when the lock or the output's power changes; a `Logic`
    /// window gets `true` once.
    fn set_shown(&self, shown: bool);
    /// Whether the last [`set_shown`](Self::set_shown) said it is shown: whether the window counts
    /// what its bindings read.
    fn shown(&self) -> bool;
    /// Whether the window's `shown-while` holds now; `None` when the window doesn't follow it,
    /// which is a window that starts shown. A window that starts hidden starts shown when it holds,
    /// and the runtime shows and hides it as it changes.
    fn shown_while(&self) -> Option<bool>;
    /// Tells the window whether it is asked to be on screen, for the config's `Surface.visible`.
    /// `set_shown(true)` starts it false and turns it true one frame later; this sets it at once:
    /// false when the window is asked to hide (it may stay mapped, lingering), true when it is
    /// asked to show again while it lingers. `set_shown(false)` leaves it false.
    fn set_visible(&self, visible: bool);
    /// Tells the window what the show that asked for it passed, for the config's
    /// `Surface.argument`; called before the window's `shown` event and its first frame, and for
    /// a window that is shown already.
    fn set_argument(&self, argument: &str);
    /// The size in logical pixels the window's content asks for, from its layout, while it isn't
    /// shown; `None` when it can't say. A reveal strip is as long as this along the window's edge
    /// where the anchors don't stretch the window.
    fn preferred_size(&self) -> Option<(u32, u32)>;
    /// Tells the window it is unmapped, for the config's `hidden` event: after the linger and
    /// after the surface is gone, before any later show.
    fn unmapped(&self);
    /// Tells the window which locks (Caps Lock, Num Lock) the keyboard has on and which modifiers
    /// are held, and whether the user types by touch (and into which kind of field), for the
    /// config's `Keyboard`.
    fn set_keyboard(&self, locks: KeyLocks, modifiers: KeyModifiers, touch: Option<InputKind>);
    /// Fills the config's `Settings` global from `settings`, the file at `path`, and says what
    /// doesn't fit, by key: where in the file, and why.
    fn set_settings(&self, settings: &Settings, path: &Path) -> Vec<Diagnostic>;
    /// Calls the public callback `name` with `args`: an IPC handler, or a handler a service's
    /// event calls. `None` when the window declares none of that name; otherwise what it returns,
    /// as text (empty for nothing). A window that follows no service updates while hidden takes the
    /// latest state first.
    fn call(&self, name: &str, args: &[String]) -> Option<Result<String, Refusal>>;
    /// The title the config gives the window, for a kind of window that has one (`NormalWindow`);
    /// `None` for any other.
    fn title(&self) -> Option<String>;
    /// The IPC handlers it declares: its public callbacks that no service's event calls.
    fn handlers(&self) -> Vec<Handler>;
    /// Whether it declares the public callback `name`, an IPC handler or a handler a service's
    /// event calls.
    fn declares(&self, name: &str) -> bool;
    /// What the window cost and demands, for `atria msg stats`. Reads state only.
    fn costs(&self) -> Costs;
    /// The window as the bridge's own type, for values only the bridge knows how to set.
    fn as_any(&self) -> &dyn Any;
}

/// What a [`ShellWindow`] reports about itself to the stats.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Costs {
    /// Heap in use that creating the window added, in bytes; `None` where nobody measured it.
    pub creation_heap: Option<i64>,
    /// Anonymous resident memory that creating the window added, in bytes; `None` where nobody
    /// measured it.
    pub creation_rss: Option<i64>,
    /// What it reads, asks and places of services now, as `Global.member`.
    pub demand: Vec<String>,
}

/// A window the config declares.
pub trait WindowKind {
    /// Its name in the config, for log lines.
    fn name(&self) -> &str;

    /// Creates a window of this kind, not shown yet.
    ///
    /// # Errors
    ///
    /// When Slint can't create the window.
    fn create(&self) -> Result<Rc<dyn ShellWindow>, PlatformError>;
}

/// What a window whose `shown-while` changed needs, from whether it is asked to be on screen and
/// whether its condition holds now: nothing when they agree, or when it has no condition.
fn following(visible: bool, holds: Option<bool>) -> Option<Visibility> {
    match holds {
        Some(true) if !visible => Some(Visibility::Show),
        Some(false) if visible => Some(Visibility::Hide),
        _ => None,
    }
}

/// What `show`, `hide` and `toggle` ask of the windows of a namespace.
#[derive(Debug, Clone, Copy)]
enum Visibility {
    Show,
    Hide,
    Toggle,
}

/// Which window of the shell: its Slint window, for as long as it exists. The runtime notes
/// the window a service callback came from, and an event that answers it finds it again here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowId(usize);

impl WindowId {
    /// The id of `window`. Two live windows never share one; a window that is gone may leave its
    /// id to the next, which the runtime only compares with the windows it has now.
    #[must_use]
    pub fn of(window: &slint::Window) -> Self {
        Self(std::ptr::from_ref(window) as usize)
    }

    /// An id for a test that has no window.
    #[doc(hidden)]
    #[must_use]
    pub fn from_raw(raw: usize) -> Self {
        Self(raw)
    }
}

enum Windows<W = Rc<dyn ShellWindow>> {
    Single(W),
    PerOutput(BTreeMap<String, W>),
}

/// What a handler answered in a window: `None` when the window doesn't declare it.
type Called = Option<Result<String, Refusal>>;

/// Runs an event's handler in a window ([`Surfaces::deliver`]).
pub type Deliver<'a> = dyn FnMut(&dyn ShellWindow) -> Option<Result<String, Refusal>> + 'a;

/// What [`dispatch`] needs of a window.
trait Callable {
    fn is(&self, id: WindowId) -> bool;
}

impl Callable for Rc<dyn ShellWindow> {
    fn is(&self, id: WindowId) -> bool {
        WindowId::of(self.window()) == id
    }
}

/// What the handlers of a call answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// The first non-empty answer, or empty text.
    pub text: String,
    /// Whether any handler answered `accept`: a handler that returns Slint's `EventResult`
    /// takes the event.
    pub accepted: bool,
}

/// The answer of a handler that returns `EventResult.accept`.
const ACCEPT: &str = "accept";

/// Calls a handler with `call` in the windows of `kinds` (each with whether it counts while
/// locked: a lock or `Logic` window):
/// in the window `reply_to` names when it is there, in the kind's window and declares the
/// handler, else once in every kind that declares it, in its window on `focused` or its first.
/// `call` answers `None` for a window that doesn't declare the handler. With
/// `lock_windows_only`, only the windows that count while locked run anything. `Ok(None)` when
/// no window declares it.
fn dispatch<'a, W: Callable + 'a>(
    kinds: impl Iterator<Item = (bool, &'a Windows<W>)> + Clone,
    focused: Option<&str>,
    lock_windows_only: bool,
    reply_to: Option<WindowId>,
    call: &mut dyn FnMut(&W) -> Option<Result<String, Refusal>>,
) -> Result<Option<Answer>, Refusal> {
    let allowed = move || {
        kinds
            .clone()
            .filter(move |(lock, _)| *lock || !lock_windows_only)
    };
    if let Some(origin) = reply_to {
        let caller = allowed().find_map(|(_, windows)| match windows {
            Windows::Single(window) => window.is(origin).then_some(window),
            Windows::PerOutput(windows) => windows.values().find(|window| window.is(origin)),
        });
        if let Some(result) = caller.and_then(&mut *call) {
            return result.map(|text| {
                Some(Answer {
                    accepted: text == ACCEPT,
                    text,
                })
            });
        }
    }
    let mut found = false;
    let mut answer = Answer {
        text: String::new(),
        accepted: false,
    };
    for (_, windows) in allowed() {
        let window = match windows {
            Windows::Single(window) => Some(window),
            Windows::PerOutput(windows) => focused
                .and_then(|output| windows.get(output))
                .or_else(|| windows.values().next()),
        };
        match window.and_then(&mut *call) {
            None => {}
            Some(Ok(text)) => {
                found = true;
                answer.accepted |= text == ACCEPT;
                if answer.text.is_empty() {
                    answer.text = text;
                }
            }
            Some(Err(message)) => return Err(message),
        }
    }
    Ok(found.then_some(answer))
}

impl Windows {
    fn get(&self, output: Option<&str>) -> Option<&Rc<dyn ShellWindow>> {
        match (self, output) {
            (Self::Single(window), None) => Some(window),
            (Self::PerOutput(windows), Some(output)) => windows.get(output),
            _ => None,
        }
    }

    fn iter(&self) -> impl Iterator<Item = (Option<&str>, &dyn ShellWindow)> {
        let single = match self {
            Self::Single(window) => Some((None, &**window)),
            Self::PerOutput(_) => None,
        };
        let per_output = match self {
            Self::PerOutput(windows) => Some(windows),
            Self::Single(_) => None,
        };
        single.into_iter().chain(
            per_output
                .into_iter()
                .flatten()
                .map(|(output, window)| (Some(output.as_str()), &**window)),
        )
    }
}

struct Entry {
    kind: Box<dyn WindowKind>,
    placement: Placement,
    windows: Windows,
    /// Whether each window is asked to be on screen, and its timers, by output (`None`: the single
    /// window). A window is shown and hidden on its own.
    instances: Vec<(Option<String>, Instance)>,
    /// What the last show passed, for windows made later (an output that came).
    argument: String,
    /// The strips that show the windows when the pointer reaches their edge, while they are
    /// hidden ([`Placement::reveal_edge`]).
    strips: Strips,
}

/// The visibility of one window of an [`Entry`].
struct Instance {
    /// Whether the window is asked to be on screen. It is mapped while it's true and while
    /// [`Self::unmap`] runs.
    visible: bool,
    /// Runs while the window lingers after being asked to hide, and unmaps it when it's done.
    unmap: Option<slint::Timer>,
    /// The countdown from a show to the hide that [`Placement::hide_after`] asks for.
    hide_after: Countdown,
    /// A hide waits for the window's own drag to end ([`Self::holds_hide`]).
    hide_deferred: bool,
    /// The compositor closed the window while no output existed, and it is still asked to be on
    /// screen: the next output presents it. A hide ends the wait.
    awaits_output: bool,
}

impl Instance {
    fn new(visible: bool, hide_after: Duration) -> Self {
        Self {
            visible,
            unmap: None,
            hide_after: Countdown::new(hide_after),
            hide_deferred: false,
            awaits_output: false,
        }
    }

    /// Whether a request to be on screen (`want`) waits: a window whose own drag is under way
    /// (`holds`) stays, since the drag has nothing to report to once the window is gone, and the
    /// hide is made when the drag ends. A show in between cancels the wait, so the last request
    /// wins, and a hide of a window that isn't asked to be visible has nothing to wait for.
    fn holds_hide(&mut self, want: bool, holds: bool) -> bool {
        if want {
            self.hide_deferred = false;
            return false;
        }
        let waits = self.visible && holds;
        self.hide_deferred |= waits;
        waits
    }

    fn mapped(&self) -> bool {
        self.visible || self.unmap.is_some()
    }
}

/// Whether a request for `want` (`None`: every instance) concerns the window on `output`
/// (`None`: the single window), whose own configured output is `configured`: a single window is
/// on the output it names, and on none a request can name otherwise.
fn selects(output: Option<&str>, configured: Option<&str>, want: Option<&str>) -> bool {
    want.is_none() || output.or(configured) == want
}

/// Whether a window made after the others (an output that came) is asked to be on screen from the
/// start: a lock window while the session is locked, a window that starts shown, a window whose
/// `shown-while` holds, and any other when every window of its kind is.
fn starts_visible(
    lock: Option<bool>,
    starts_hidden: bool,
    holds: Option<bool>,
    siblings: &[bool],
) -> bool {
    if let Some(locked) = lock {
        return locked;
    }
    if !starts_hidden {
        return true;
    }
    holds.unwrap_or(!siblings.is_empty() && siblings.iter().all(|visible| *visible))
}

/// What a hidden entry's reveal strips were made for, and the strips.
#[derive(Default)]
struct Strips {
    /// The placement of each window, by output, as the strips were made.
    made_for: Vec<(Option<String>, LayerConfig, u32, u32)>,
    /// A strip goes with its guard, by the output of its window.
    held: Vec<(Option<String>, RevealStrip)>,
}

impl Entry {
    fn instance(&self, output: Option<&str>) -> Option<&Instance> {
        self.instances
            .iter()
            .find(|(key, _)| key.as_deref() == output)
            .map(|(_, instance)| instance)
    }

    /// Whether any window is asked to be on screen.
    fn visible(&self) -> bool {
        self.instances.iter().any(|(_, instance)| instance.visible)
    }

    /// Whether any window is mapped.
    fn mapped(&self) -> bool {
        self.instances.iter().any(|(_, instance)| instance.mapped())
    }

    fn mapped_on(&self, output: Option<&str>) -> bool {
        self.instance(output).is_some_and(Instance::mapped)
    }

    /// The windows asked to be on screen, by output.
    fn visible_windows(&self) -> impl Iterator<Item = (Option<&str>, &dyn ShellWindow)> {
        self.windows.iter().filter(|(output, _)| {
            self.instance(*output)
                .is_some_and(|instance| instance.visible)
        })
    }

    /// The outputs (`None`: the single window) of the windows a request for `want` concerns.
    fn selected(&self, want: Option<&str>) -> Vec<Option<String>> {
        self.windows
            .iter()
            .filter(|(output, window)| {
                selects(
                    *output,
                    placement_of(*window, *output).layer.output.as_deref(),
                    want,
                )
            })
            .map(|(output, _)| output.map(str::to_owned))
            .collect()
    }

    /// Whether `show`, `hide` and `toggle` act on it: a window that starts hidden, and a normal
    /// window, which its user can close and the config can open again.
    fn openable(&self) -> bool {
        !matches!(self.placement.role, WindowRole::Logic)
            && (self.placement.starts_hidden || self.placement.is_normal())
    }
}

/// What asking a window of `linger` to be visible or hidden does, given whether it is `visible`
/// and `lingering` now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The request is what it already is.
    Nothing,
    /// Map the window.
    Show,
    /// Unmap the window at once.
    Hide,
    /// Release keyboard and pointer, and unmap after the linger.
    Linger,
    /// Cancel the unmap and take keyboard and pointer back: no remap.
    Restore,
}

fn step(visible: bool, lingering: bool, want: bool, linger: Duration) -> Step {
    match (want, visible, lingering) {
        (true, true, _) | (false, false, _) => Step::Nothing,
        (true, false, true) => Step::Restore,
        (true, false, false) => Step::Show,
        (false, true, _) if linger.is_zero() => Step::Hide,
        (false, true, _) => Step::Linger,
    }
}

/// What the runtime is told when the pointer reaches a reveal strip: the window's namespace and output.
type RevealWake = Rc<dyn Fn(String, Option<String>)>;

/// What the runtime does with every new window before it's placed.
type Prepare = Box<dyn Fn(&dyn ShellWindow)>;

/// The windows that [`Surfaces::after_settled`] waits for, and what waits.
struct Settle {
    left: Cell<usize>,
    done: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl Settle {
    fn one_drawn(&self) {
        self.left.update(|n| n.saturating_sub(1));
        if self.left.get() == 0 {
            self.finish();
        }
    }

    fn finish(&self) {
        let done = self.done.borrow_mut().take();
        if let Some(done) = done {
            done();
        }
    }
}

/// The config's windows on screen. UI thread only.
pub struct Surfaces {
    platform: Handle,
    settings: Settings,
    settings_path: PathBuf,
    /// Settings problems are the same for every window: logged for the first one after a change.
    report_settings: Cell<bool>,
    /// The settings problems last logged.
    reported: RefCell<Vec<String>>,
    prepare: Option<Prepare>,
    started: Instant,
    entries: Vec<Entry>,
    /// The placement each shown window was last placed with (its output set), by its Slint
    /// window's address.
    placed: RefCell<HashMap<usize, Placement>>,
    /// The outputs the compositor has powered off; windows on them count as hidden.
    powered_off: Vec<String>,
    /// Whether the windows were last told that the session is locked, which counts them as hidden
    /// too: the compositor shows nothing but the lock windows meanwhile.
    told_locked: bool,
    /// Told when a lingering window's time is up, so the runtime calls [`Self::lingers_ended`].
    linger_wake: Option<Rc<dyn Fn()>>,
    /// Told the namespace and output of a hidden window whose reveal strip the pointer reached, so
    /// the runtime shows it there.
    reveal_wake: Option<RevealWake>,
    /// The outputs that windows name and that don't exist, which were logged as waited for.
    waiting: RefCell<BTreeSet<String>>,
}

impl std::fmt::Debug for Surfaces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Surfaces")
            .field(
                "windows",
                &self
                    .entries
                    .iter()
                    .map(|entry| entry.kind.name())
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

impl Surfaces {
    /// No windows yet and no settings. `started` is when the process
    /// started: first-frame milestones are logged relative to it.
    pub fn new(platform: Handle, started: Instant) -> Self {
        Self {
            platform,
            settings: Settings::default(),
            settings_path: PathBuf::new(),
            report_settings: Cell::new(false),
            reported: RefCell::default(),
            prepare: None,
            started,
            entries: Vec::new(),
            placed: RefCell::default(),
            powered_off: Vec::new(),
            told_locked: false,
            linger_wake: None,
            reveal_wake: None,
            waiting: RefCell::default(),
        }
    }

    /// Calls `wake` on the UI thread when a window that was asked to hide has lingered for its
    /// `linger`, and when a drag that held a window ended; the caller then calls
    /// [`Self::lingers_ended`] from where it handles its commands.
    pub fn set_linger_wake(&mut self, wake: impl Fn() + 'static) {
        let wake: Rc<dyn Fn()> = Rc::new(wake);
        // the end of a drag releases the hides that waited for it, where lingers end
        self.platform.on_drag_ended({
            let wake = Rc::clone(&wake);
            move || wake()
        });
        self.linger_wake = Some(wake);
    }

    /// Calls `wake` on the UI thread with a hidden window's namespace and the output of its strip
    /// (`None` for a window that isn't per output) when the pointer reaches the strip along its edge
    /// (`LayerWindow.reveal-edge`) or a finger touches it; the caller then calls [`Self::show`].
    pub fn set_reveal_wake(&mut self, wake: impl Fn(String, Option<String>) + 'static) {
        self.reveal_wake = Some(Rc::new(wake));
    }

    /// Calls `prepare` with every window created from now on, after the settings and
    /// before it's placed: where the runtime pushes service state.
    pub fn set_prepare(&mut self, prepare: impl Fn(&dyn ShellWindow) + 'static) {
        self.prepare = Some(Box::new(prepare));
    }

    /// Every window, shown or not.
    pub fn windows(&self) -> impl Iterator<Item = &dyn ShellWindow> {
        self.entries
            .iter()
            .flat_map(|entry| entry.windows.iter().map(|(_, window)| window))
    }

    /// The windows that are a [`WindowRole::Logic`]: they never map, so they draw no frame.
    pub fn logic_windows(&self) -> impl Iterator<Item = &dyn ShellWindow> {
        self.entries
            .iter()
            .filter(|entry| matches!(entry.placement.role, WindowRole::Logic))
            .flat_map(|entry| entry.windows.iter().map(|(_, window)| window))
    }

    /// Creates the windows of `kinds` in place of the current ones, which are hidden and dropped
    /// first, and shows those that start shown. A window that fails is logged and left out.
    pub fn replace(&mut self, kinds: Vec<Box<dyn WindowKind>>) {
        self.clear();
        self.add(kinds);
    }

    /// Creates the windows of `kinds` next to the current ones and shows those that aren't on
    /// demand, and those whose `shown-while` holds. A window that fails is logged and left out.
    pub fn add(&mut self, kinds: Vec<Box<dyn WindowKind>>) {
        self.report_settings.set(true);
        let outputs = self.platform.outputs();
        for kind in kinds {
            // the first window says where its kind goes, once its settings have arrived
            let Some(first) = create(&*kind) else {
                continue;
            };
            self.prepare_window(&*first, None, kind.name());
            let placement = first.placement();
            if matches!(placement.role, WindowRole::Logic) {
                // it never maps: its demand counts as if it were shown, and nothing draws
                first.set_shown(true);
                self.entries.push(Entry {
                    strips: Strips::default(),
                    argument: String::new(),
                    instances: vec![(None, Instance::new(false, Duration::ZERO))],
                    windows: Windows::Single(first),
                    placement,
                    kind,
                });
                continue;
            }
            let windows = if placement.per_output {
                let mut first = Some(first);
                let mut windows = BTreeMap::new();
                // `output` limits the kind to that one
                let limit = placement.layer.output.as_deref();
                for output in outputs
                    .iter()
                    .filter(|output| limit.is_none_or(|name| output.name == name))
                {
                    let window = match first.take() {
                        Some(window) => {
                            window.set_output(output);
                            Some(window)
                        }
                        None => create(&*kind).inspect(|window| {
                            self.prepare_window(&**window, Some(output), kind.name());
                        }),
                    };
                    if let Some(window) = window {
                        self.mark_lock(&*window, placement.is_lock(), &output.name);
                        windows.insert(output.name.clone(), window);
                    }
                }
                Windows::PerOutput(windows)
            } else {
                Windows::Single(first)
            };
            let locked = self.lock_active();
            let instances = windows
                .iter()
                .map(|(output, window)| {
                    let visible = if placement.is_lock() {
                        locked
                    } else {
                        match window.shown_while() {
                            Some(holds) if placement.starts_hidden => holds,
                            _ => !placement.starts_hidden,
                        }
                    };
                    let mut instance = Instance::new(visible, placement.hide_after);
                    if visible && placement.starts_hidden {
                        instance.hide_after.shown(self.linger_wake.clone());
                    }
                    (output.map(str::to_owned), instance)
                })
                .collect();
            let entry = Entry {
                kind,
                placement,
                windows,
                instances,
                argument: String::new(),
                strips: Strips::default(),
            };
            self.present(&entry);
            self.entries.push(entry);
        }
        self.declare_lock_kind();
        self.sync_strips();
    }

    /// Tells the platform whether the config has a lock window kind, which decides whether a lock
    /// may start while no output shows one.
    fn declare_lock_kind(&self) {
        let present = self.entries.iter().any(|entry| entry.placement.is_lock());
        self.platform.set_lock_window_kind(present);
    }

    /// The settle point: runs `done` once the windows that are shown now have drawn, which is where
    /// the runtime ends the freeze of a reload and starts what waited for the first frames. Windows
    /// that are shown and haven't drawn since they were shown are waited for: the windows of a
    /// load that were just made, or shown. A window that starts hidden, a lock window while the
    /// session isn't locked and a `Logic` window (it never maps, so it has no frame) aren't.
    ///
    /// `done` runs after the last of them has committed a frame, or after `limit` when one doesn't
    /// (an output that is off, a renderer that reports no frames), whichever comes first; at once
    /// when every shown window has drawn already. It runs in the event-loop turn of that frame or of
    /// the limit, once. UI thread only.
    pub fn after_settled(&self, limit: Duration, done: impl FnOnce() + 'static) {
        let undrawn: Vec<&dyn ShellWindow> = self
            .entries
            .iter()
            .flat_map(|entry| entry.visible_windows().map(|(_, window)| window))
            .filter(|window| {
                self.platform
                    .frame_stats(window.window())
                    .is_some_and(|stats| stats.shown_frame_ns.is_none())
            })
            .collect();
        if undrawn.is_empty() {
            done();
            return;
        }
        let waiting = Rc::new(Settle {
            left: Cell::new(undrawn.len()),
            done: RefCell::new(Some(Box::new(done))),
        });
        for window in undrawn {
            let hook = Rc::clone(&waiting);
            let hooked = self
                .platform
                .after_next_frame(window.window(), move || hook.one_drawn());
            if let Err(source) = hooked {
                debug!(
                    error = &source as &dyn std::error::Error,
                    "no frame hook for this window"
                );
                waiting.one_drawn();
            }
        }
        slint::Timer::single_shot(limit, move || waiting.finish());
    }

    /// Hides and drops every window.
    pub fn clear(&mut self) {
        // a drag out of a window that goes has nothing to report to
        self.platform.cancel_drag();
        for entry in self.entries.drain(..) {
            for (_, window) in entry.windows.iter() {
                hide(window, entry.kind.name());
            }
        }
        self.placed.borrow_mut().clear();
        // the windows made next are told the live state
        self.told_locked = self.lock_active();
        self.declare_lock_kind();
    }

    /// Places shown windows again whose placement changed since they were placed, for example
    /// because it's bound to a setting. Whether a window is per output or starts hidden, and the
    /// namespace `show` and `hide` find it by, stay as they were when it was created.
    pub fn placements_changed(&mut self) {
        for entry in &self.entries {
            for (output, window) in entry.visible_windows() {
                let placed = self.placed.borrow().get(&key(window)).cloned();
                if placed.is_some_and(|placed| !placed.same_surface(&placement_of(window, output)))
                {
                    debug!(window = entry.kind.name(), "placement changed");
                    if let Some(missing) = self.missing_output(window, output) {
                        // it comes back when the output does (`outputs_changed`), or when its
                        // placement names another one
                        self.note_placed(window, output);
                        self.wait_for(&missing);
                        if window.window().is_visible() {
                            hide(window, entry.kind.name());
                        }
                    } else {
                        self.present_window(window, &entry.placement, output);
                    }
                }
            }
        }
        self.sync_strips();
    }

    /// Makes the reveal strips of the hidden windows that ask for one (`LayerWindow.reveal-edge`),
    /// drops those of windows that are shown, lingering or no longer ask, and while the session is
    /// locked. Makes them again when what the windows ask for changed, so call it after anything
    /// that does: a show or hide, the outputs, the placement, the lock.
    fn sync_strips(&mut self) {
        let locked = self.lock_active();
        let outputs = self.platform.outputs();
        let Some(wake) = self.reveal_wake.clone() else {
            return;
        };
        for entry in &mut self.entries {
            let wants = !locked
                && entry.placement.starts_hidden
                && entry.placement.role == WindowRole::Layer;
            if !wants {
                entry.strips = Strips::default();
                continue;
            }
            let made_for: Vec<_> = entry
                .windows
                .iter()
                .filter(|(output, _)| !entry.mapped_on(*output))
                .map(|(output, window)| (output, window, placement_of(window, output)))
                // without its output the compositor would pick one: a strip there would catch the
                // pointer for a window that waits elsewhere
                .filter(|(_, _, live)| {
                    exists(
                        live.layer.output.as_deref(),
                        outputs.iter().map(|known| known.name.as_str()),
                    )
                })
                .map(|(output, window, live)| {
                    let horizontal = live.layer.anchor.edge().is_some_and(Edge::is_horizontal);
                    let extent = window
                        .preferred_size()
                        .map(|(width, height)| if horizontal { width } else { height })
                        .or_else(|| {
                            outputs
                                .iter()
                                .filter(|known| output.is_none_or(|name| known.name == name))
                                .map(|known| {
                                    u32::try_from(if horizontal {
                                        known.width
                                    } else {
                                        known.height
                                    })
                                    .unwrap_or(0)
                                })
                                .max()
                        })
                        .unwrap_or(0);
                    (
                        output.map(str::to_owned),
                        live.layer,
                        live.reveal_edge,
                        extent,
                    )
                })
                .collect();
            if made_for == entry.strips.made_for {
                continue;
            }
            let held = made_for
                .iter()
                .filter(|(_, _, thickness, _)| *thickness > 0)
                .filter_map(|(output, layer, thickness, extent)| {
                    let wake = Rc::clone(&wake);
                    let namespace = entry.placement.layer.namespace.clone();
                    let woken = output.clone();
                    self.platform
                        .reveal_strip(layer, *extent, *thickness, move || {
                            wake(namespace.clone(), woken.clone());
                        })
                        .map(|strip| (output.clone(), strip))
                })
                .collect();
            entry.strips = Strips { made_for, held };
        }
    }

    /// Whether the session is locked or being locked: the lock windows are on screen.
    fn lock_active(&self) -> bool {
        self.platform.lock_state().is_held()
    }

    /// Shows the lock windows while the session is locked or being locked, and hides them
    /// otherwise. The other windows stay mapped but count as hidden meanwhile: `Surface.shown` is
    /// false in them, so their demand is dropped and nothing samples for a screen nobody sees.
    pub fn lock_changed(&mut self) {
        let active = self.lock_active();
        let hides_others = std::mem::replace(&mut self.told_locked, active) != active;
        if hides_others {
            let outputs = self.output_names();
            for (output, window) in self
                .entries
                .iter()
                .filter(|entry| !entry.placement.is_lock())
                .flat_map(Entry::visible_windows)
            {
                window.set_shown(on_screen(active, &outputs, &self.powered_off, output));
            }
        }
        let mut entries = std::mem::take(&mut self.entries);
        for entry in &mut entries {
            if !entry.placement.is_lock() || entry.visible() == active {
                continue;
            }
            for (_, instance) in &mut entry.instances {
                instance.visible = active;
            }
            if active {
                self.present(entry);
            } else {
                for (_, window) in entry.windows.iter() {
                    hide(window, entry.kind.name());
                }
            }
        }
        self.entries = entries;
        self.sync_strips();
    }

    /// Takes the names of the outputs the compositor has powered off. A shown window counts as
    /// shown only while its output is powered (a window on no particular output: while any output
    /// is), so `Surface.shown` is false and its demand is dropped meanwhile. Windows stay mapped,
    /// and lock windows ignore power. While the session is locked every other window counts as
    /// hidden already, and the power only counts once it unlocks.
    pub fn set_powered_off(&mut self, names: Vec<String>) {
        let before = std::mem::replace(&mut self.powered_off, names);
        if self.told_locked {
            return;
        }
        let outputs = self.output_names();
        let changes = power_changes(
            self.entries
                .iter()
                .filter(|entry| !entry.placement.is_lock())
                .flat_map(Entry::visible_windows),
            &outputs,
            &before,
            &self.powered_off,
        );
        for (window, shown) in changes {
            debug!(shown, "output power changed a window");
            window.set_shown(shown);
        }
    }

    fn output_names(&self) -> Vec<String> {
        self.platform
            .outputs()
            .into_iter()
            .map(|output| output.name)
            .collect()
    }

    /// Tells every window the locks the keyboard has on, the modifiers held and whether the user
    /// types by touch.
    pub fn keyboard_changed(&self) {
        let locks = self.platform.locks();
        let modifiers = self.platform.modifiers();
        let touch = self.platform.touch_typing();
        for window in self.windows() {
            window.set_keyboard(locks, modifiers, touch);
        }
    }

    /// Brings windows in line with the outputs: new outputs get per-output windows, windows of
    /// removed outputs go, and a single window the compositor closed (as it does to the surfaces
    /// on an output that goes) is shown again, unless it starts hidden or is a normal window its
    /// user closed: then it counts as hidden. A single window closed while no output exists is shown
    /// when one comes, if nothing hid it meanwhile.
    pub fn outputs_changed(&mut self) {
        let outputs = self.platform.outputs();
        let appeared: Vec<String> = {
            let mut waiting = self.waiting.borrow_mut();
            let appeared = waiting
                .iter()
                .filter(|name| outputs.iter().any(|known| &known.name == *name))
                .cloned()
                .collect();
            waiting.retain(|name| !outputs.iter().any(|known| &known.name == name));
            appeared
        };
        let mut entries = std::mem::take(&mut self.entries);
        for entry in &mut entries {
            // the compositor closes the strips of an output that goes
            entry.strips = Strips::default();
            if matches!(entry.windows, Windows::Single(_)) {
                self.single_window_after_outputs_changed(entry, &outputs, &appeared);
                continue;
            }
            let Windows::PerOutput(windows) = &mut entry.windows else {
                continue;
            };
            let name = entry.kind.name();
            windows.retain(|output, window| {
                let known = outputs.iter().find(|known| &known.name == output);
                if let Some(known) = known {
                    window.set_output(known);
                } else {
                    debug!(window = name, output, "output gone");
                    hide(&**window, name);
                }
                known.is_some()
            });
            entry
                .instances
                .retain(|(key, _)| key.as_ref().is_none_or(|key| windows.contains_key(key)));
            let limit = entry.placement.layer.output.as_deref();
            for output in outputs
                .iter()
                .filter(|output| limit.is_none_or(|name| output.name == name))
            {
                if windows.contains_key(&output.name) {
                    continue;
                }
                if let Some(window) = create(&*entry.kind) {
                    self.prepare_window(&*window, Some(output), name);
                    self.mark_lock(&*window, entry.placement.is_lock(), &output.name);
                    window.set_argument(&entry.argument);
                    let siblings: Vec<bool> = entry
                        .instances
                        .iter()
                        .map(|(_, instance)| instance.visible)
                        .collect();
                    let visible = starts_visible(
                        entry.placement.is_lock().then(|| self.lock_active()),
                        entry.placement.starts_hidden,
                        window
                            .shown_while()
                            .filter(|_| entry.placement.starts_hidden),
                        &siblings,
                    );
                    let mut instance = Instance::new(visible, entry.placement.hide_after);
                    if visible {
                        if entry.placement.starts_hidden {
                            instance.hide_after.shown(self.linger_wake.clone());
                        }
                        self.present_window(&*window, &entry.placement, Some(&output.name));
                    }
                    entry.instances.push((Some(output.name.clone()), instance));
                    windows.insert(output.name.clone(), window);
                }
            }
        }
        self.entries = entries;
        self.sync_strips();
    }

    /// What a single window does when the outputs changed under it: one the compositor closed is
    /// shown again unless it starts hidden or is a normal window its user closed, and one whose
    /// output is gone waits for it, hidden. One closed while no output exists, and still asked to
    /// be on screen, waits for any output, and a hide ends the wait.
    fn single_window_after_outputs_changed(
        &self,
        entry: &mut Entry,
        outputs: &[Output],
        appeared: &[String],
    ) {
        let Windows::Single(window) = &entry.windows else {
            return;
        };
        let name = entry.kind.name();
        if !entry.mapped_on(None) || window.window().is_visible() {
            return;
        }
        let wanted = placement_of(&**window, None).layer.output;
        let missing = wanted
            .as_ref()
            .filter(|wanted| !outputs.iter().any(|known| &known.name == *wanted));
        let came = wanted
            .as_ref()
            .is_some_and(|wanted| appeared.contains(wanted));
        let Some((_, instance)) = entry.instances.iter_mut().find(|(key, _)| key.is_none()) else {
            return;
        };
        if let Some(missing) = missing {
            // it was on the output that went, and comes back with it
            self.wait_for(missing);
            hide(&**window, name);
        } else if instance.unmap.take().is_some() {
            debug!(window = name, "closed by the compositor while lingering");
            window.set_shown(false);
            window.unmapped();
        } else if came {
            debug!(window = name, "its output came");
            self.present_window(&**window, &entry.placement, None);
        } else if instance.awaits_output && !outputs.is_empty() {
            debug!(
                window = name,
                "an output came for a window that waited for one"
            );
            instance.awaits_output = false;
            self.present_window(&**window, &entry.placement, None);
        } else if instance.visible && outputs.is_empty() {
            // the compositor closed it for want of an output: still wanted, it waits for one
            instance.awaits_output = true;
            window.set_shown(false);
            window.unmapped();
        } else if entry.placement.starts_hidden || entry.placement.is_normal() {
            // a window that starts hidden, or one its user closed
            instance.visible = false;
            instance.hide_after.hidden();
            window.set_shown(false);
            window.unmapped();
        } else if !outputs.is_empty() {
            debug!(window = name, "closed by the compositor, shown again");
            self.present_window(&**window, &entry.placement, None);
        }
    }

    /// Fills every window's `Settings` global from `settings`, loaded from `path`, and windows
    /// created later. What doesn't fit the config's `Settings` is logged once, with its place in
    /// the file.
    pub fn set_settings(&mut self, settings: Settings, path: PathBuf) {
        self.settings = settings;
        self.settings_path = path;
        self.report_settings.set(true);
        for window in self.windows() {
            self.apply_settings(window);
        }
    }

    /// Shows the windows with `namespace` that start hidden, and the normal windows: every
    /// instance of a per-output window, or only the one on `output`. `false` when there are none.
    pub fn show(&mut self, namespace: &str, output: Option<&str>) -> bool {
        self.show_with(namespace, output, "")
    }

    /// Shows them like [`Self::show`] and gives them `argument` as `Surface.argument`, before their
    /// `shown` event and first frame; a window that is shown already takes it in place.
    pub fn show_with(&mut self, namespace: &str, output: Option<&str>, argument: &str) -> bool {
        self.set_visible(namespace, output, Visibility::Show, argument)
    }

    /// Hides the windows with `namespace` that start hidden, and the normal windows, on every
    /// output or only on `output`. `false` when there are none.
    pub fn hide(&mut self, namespace: &str, output: Option<&str>) -> bool {
        self.set_visible(namespace, output, Visibility::Hide, "")
    }

    /// Shows the windows that start hidden with `namespace` if they're hidden, hides them
    /// otherwise: on `output` its instance's state decides, without it a per-output window is hidden
    /// when any instance is shown. `false` when there are none.
    pub fn toggle(&mut self, namespace: &str, output: Option<&str>) -> bool {
        self.set_visible(namespace, output, Visibility::Toggle, "")
    }

    /// Shows or hides the window with `namespace` (its instance on `output`, for a per-output
    /// window) as its `shown-while` holds now, after it changed: a change that came back before
    /// this runs leaves it as it is, so a window whose condition went false and true again in one
    /// batch isn't hidden. Each instance follows its own condition. `false` when there is none.
    pub fn follow(&mut self, namespace: &str, output: Option<&str>) -> bool {
        let state = self
            .entries
            .iter()
            .filter(|entry| entry.openable() && entry.placement.layer.namespace == namespace)
            .find_map(|entry| {
                let key = entry.selected(output).into_iter().next()?;
                let window = entry.windows.get(key.as_deref())?;
                let visible = entry.instance(key.as_deref())?.visible;
                Some((visible, window.shown_while()))
            });
        let Some((visible, holds)) = state else {
            return false;
        };
        following(visible, holds)
            .is_none_or(|request| self.set_visible(namespace, output, request, ""))
    }

    /// Calls the IPC handler `name` with `args` once in every kind of window that declares it,
    /// hidden or not: for a per-output kind, in its window on `focused` (the output with the
    /// focus, when the caller knows it), otherwise in its first. Returns the first non-empty
    /// answer, or empty text.
    ///
    /// # Errors
    ///
    /// When no window's config declares the handler (the handlers a service's events call are
    /// not IPC handlers), or a call fails; the kinds after it aren't called. The refusal for an
    /// unknown handler suggests the closest names.
    pub fn call(
        &self,
        name: &str,
        args: &[String],
        focused: Option<&str>,
    ) -> Result<String, Refusal> {
        if !self
            .listing()
            .handlers
            .iter()
            .any(|handler| handler.name == name)
        {
            return Err(self.unknown_handler(name));
        }
        self.call_where(name, focused, false, false, None, &mut |window| {
            window.call(name, args)
        })
        .map(|answer| answer.text)
    }

    /// The windows [`call`](Self::call) would reach that don't count what their bindings read:
    /// the hidden ones, and while the session is locked only the lock windows, which are shown.
    /// Their handlers read services nobody keeps current. Empty when every window it reaches is
    /// shown.
    pub fn hidden_targets(&self, name: &str, focused: Option<&str>) -> Vec<Rc<dyn ShellWindow>> {
        let mut hidden = Vec::new();
        // a refusal here is `call`'s to give: an unknown handler reaches no window
        let _unknown = self.call_where(
            name,
            focused,
            self.lock_active(),
            false,
            None,
            &mut |window| {
                if !window.declares(name) {
                    return None;
                }
                if !window.shown() {
                    hidden.push(Rc::clone(window));
                }
                Some(Ok(String::new()))
            },
        );
        hidden
    }

    /// Calls the handler a service's event names, in any window that declares the callback (an
    /// IPC call reaches only [`call`](Self::call)'s handlers), and answers whether any handler
    /// took the event (see [`Answer`]). An event that answers a call a window made (`reply_to`)
    /// runs in that window when it still exists and declares the handler; any other runs as
    /// `call` says. While the session is locked or being locked, only the handlers of lock and
    /// `Logic` windows run, and an `input` event (a key or button of a device: no one's decision
    /// at the lock screen) only those of lock windows.
    ///
    /// # Errors
    ///
    /// When no window's config declares the handler, or a call fails.
    pub fn notify(
        &self,
        name: &str,
        args: &[String],
        focused: Option<&str>,
        reply_to: Option<WindowId>,
        input: bool,
    ) -> Result<Answer, Refusal> {
        self.deliver(name, focused, reply_to, input, &mut |window| {
            window.call(name, args)
        })
    }

    /// Delivers a service's event to the windows [`notify`](Self::notify) would call, with
    /// `call` running the handler `name` in a window: for arguments of the handler's own types,
    /// which text can't carry (an enum, a struct). `call` answers `None` for a window that
    /// doesn't declare the handler.
    ///
    /// # Errors
    ///
    /// As [`notify`](Self::notify).
    pub fn deliver(
        &self,
        name: &str,
        focused: Option<&str>,
        reply_to: Option<WindowId>,
        input: bool,
        call: &mut Deliver<'_>,
    ) -> Result<Answer, Refusal> {
        let lock_windows_only = self.lock_active();
        if lock_windows_only {
            debug!(
                handler = name,
                input,
                "while locked, a service event reaches lock and Logic windows only, an input event lock windows"
            );
        }
        self.call_where(
            name,
            focused,
            lock_windows_only,
            input,
            reply_to,
            &mut |window| call(&**window),
        )
    }

    fn call_where(
        &self,
        name: &str,
        focused: Option<&str>,
        lock_windows_only: bool,
        input: bool,
        reply_to: Option<WindowId>,
        call: &mut dyn FnMut(&Rc<dyn ShellWindow>) -> Called,
    ) -> Result<Answer, Refusal> {
        let kinds = self
            .entries
            .iter()
            .map(|entry| (entry.placement.hears_while_locked(input), &entry.windows));
        let found = dispatch(kinds, focused, lock_windows_only, reply_to, call)?;
        found.ok_or_else(|| self.unknown_handler(name))
    }

    fn unknown_handler(&self, name: &str) -> Refusal {
        let names: Vec<String> = self
            .listing()
            .handlers
            .into_iter()
            .map(|h| h.name)
            .collect();
        unknown(
            ErrorCode::UnknownHandler,
            &format!("the config has no IPC handler `{name}`"),
            name,
            &names,
            "no handlers",
        )
    }

    /// What the config offers to `call`, `show`, `hide`, and `toggle`: the handlers of every
    /// kind of window (a per-output kind through its first window), and the windows that start
    /// hidden or are normal windows.
    #[must_use]
    pub fn listing(&self) -> Listing {
        let mut listing = Listing::default();
        for entry in &self.entries {
            if let Some((_, window)) = entry.windows.iter().next() {
                listing.handlers.extend(window.handlers());
            }
            if entry.openable() {
                listing.windows.push(Window {
                    namespace: entry.placement.layer.namespace.clone(),
                    instances: if entry.placement.per_output {
                        Instances::PerOutput
                    } else {
                        Instances::Single
                    },
                    shown: entry.mapped(),
                    outputs: entry
                        .windows
                        .iter()
                        .filter_map(|(output, _)| output.map(String::from))
                        .collect(),
                    title: entry.windows.iter().find_map(|(_, window)| window.title()),
                });
            }
        }
        listing
    }

    /// Every window of the kind with layer-shell namespace `namespace`, shown or hidden, with the
    /// output of its instance; `output` keeps only the instance on that output.
    pub fn windows_named<'a>(
        &'a self,
        namespace: &'a str,
        output: Option<&'a str>,
    ) -> impl Iterator<Item = (Option<&'a str>, &'a dyn ShellWindow)> + 'a {
        self.entries
            .iter()
            .filter(move |entry| entry.placement.layer.namespace == namespace)
            .flat_map(|entry| entry.windows.iter())
            .filter(move |(window_output, _)| output.is_none() || *window_output == output)
    }

    /// The windows of the kind with layer-shell namespace `namespace`, or every kind but a
    /// `Logic` when `None`, with the namespace, the output of the instance and whether it is on
    /// screen; `output` keeps only the instance on that output.
    pub fn windows_with_state<'a>(
        &'a self,
        namespace: Option<&'a str>,
        output: Option<&'a str>,
    ) -> impl Iterator<Item = (&'a str, Option<&'a str>, bool, &'a dyn ShellWindow)> + 'a {
        self.entries
            .iter()
            .filter(move |entry| match namespace {
                Some(namespace) => entry.placement.layer.namespace == namespace,
                None => !matches!(entry.placement.role, WindowRole::Logic),
            })
            .flat_map(move |entry| {
                entry
                    .windows
                    .iter()
                    .filter(move |(window_output, _)| output.is_none() || *window_output == output)
                    .map(move |(window_output, window)| {
                        (
                            entry.placement.layer.namespace.as_str(),
                            window_output,
                            entry.mapped_on(window_output),
                            window,
                        )
                    })
            })
    }

    /// Every window's numbers for `atria msg stats`: placement, size and scale, the heap its
    /// creation cost, the frames it drew, and what it wants of services. Reads counters only.
    #[must_use]
    pub fn window_stats(&self) -> Vec<WindowStats> {
        let mut stats = Vec::new();
        for entry in &self.entries {
            for (output, window) in entry.windows.iter() {
                let slint_window = window.window();
                let scale = slint_window.scale_factor();
                let size = slint_window.size().to_logical(scale);
                let costs = window.costs();
                let frames = self.platform.frame_stats(slint_window).unwrap_or_default();
                let drawn = frames.drawn.max(1);
                let first_frame_ms = frames.first_frame.map(|at| {
                    u64::try_from(at.saturating_duration_since(self.started).as_millis())
                        .unwrap_or(u64::MAX)
                });
                let pointer = self
                    .platform
                    .pointer(slint_window)
                    .map(|(x, y)| PointerAt { x, y });
                stats.push(WindowStats {
                    namespace: entry.placement.layer.namespace.clone(),
                    kind: entry.kind.name().to_owned(),
                    instances: if entry.placement.per_output {
                        Instances::PerOutput
                    } else {
                        Instances::Single
                    },
                    starts_hidden: entry.placement.starts_hidden,
                    role: match entry.placement.role {
                        WindowRole::Layer => ipc::SurfaceRole::Layer,
                        WindowRole::Lock => ipc::SurfaceRole::Lock,
                        WindowRole::Normal { .. } => ipc::SurfaceRole::Normal,
                        WindowRole::Logic => ipc::SurfaceRole::Logic,
                    },
                    output: output
                        .map(String::from)
                        .or_else(|| entry.placement.layer.output.clone()),
                    shown: entry.mapped_on(output) && slint_window.is_visible(),
                    reveal_strip: entry
                        .strips
                        .held
                        .iter()
                        .any(|(strip_output, _)| strip_output.as_deref() == output),
                    width: round_u32(size.width),
                    height: round_u32(size.height),
                    scale_milli: round_u32(scale * 1000.0),
                    creation_heap: costs.creation_heap,
                    creation_rss: costs.creation_rss,
                    frames: Frames {
                        drawn: frames.drawn,
                        mean_us: micros(frames.total) / drawn,
                        max_us: micros(frames.longest),
                        last_minute: frames.last_minute,
                    },
                    demand: costs.demand,
                    first_frame_ms,
                    last_frame_ns: frames.last_frame_ns,
                    pointer,
                    title: window.title(),
                    placement: matches!(entry.placement.role, WindowRole::Layer).then(|| {
                        layer_placement(
                            &entry.placement.layer,
                            (round_u32(size.width), round_u32(size.height)),
                        )
                    }),
                    shown_frame_ns: frames.shown_frame_ns,
                    keyboard_focused: self.platform.has_keyboard(slint_window),
                });
            }
        }
        stats
    }

    /// The refusal for `show`, `hide`, or `toggle` of a namespace no window that starts hidden has,
    /// or of an `output` none of its instances is on, with the closest namespaces as hints.
    #[must_use]
    pub fn no_window(&self, namespace: &str, output: Option<&str>) -> Refusal {
        let namespaces: Vec<String> = self
            .listing()
            .windows
            .into_iter()
            .map(|window| window.namespace)
            .collect();
        let message = match output {
            Some(output) => format!(
                "no window that starts hidden has the namespace `{namespace}` on the output `{output}`"
            ),
            None => format!("no window that starts hidden has the namespace `{namespace}`"),
        };
        unknown(
            ErrorCode::NotFound,
            &message,
            namespace,
            &namespaces,
            "no windows that start hidden",
        )
    }

    /// The refusal for a request about the windows of a namespace, or of one output, that no
    /// window matches, with the closest namespaces as hints.
    #[must_use]
    pub fn no_window_named(&self, namespace: &str, output: Option<&str>) -> Refusal {
        let namespaces: Vec<String> = self
            .entries
            .iter()
            .map(|entry| entry.placement.layer.namespace.clone())
            .collect();
        let message = match output {
            Some(output) => {
                format!("no window with the namespace `{namespace}` is on the output `{output}`")
            }
            None => format!("no window has the namespace `{namespace}`"),
        };
        unknown(
            ErrorCode::NotFound,
            &message,
            namespace,
            &namespaces,
            "no windows",
        )
    }

    /// Asks one window of `entry` to be on screen or not, as [`step`] says; whether it was shown
    /// (or restored), which its group answers.
    fn set_instance(
        &self,
        entry: &mut Entry,
        key: Option<&str>,
        visible: bool,
        argument: &str,
    ) -> bool {
        let wake = self.linger_wake.clone();
        let Some(window) = entry.windows.get(key) else {
            return false;
        };
        let Some(instance) = entry
            .instances
            .iter_mut()
            .find(|(instance_key, _)| instance_key.as_deref() == key)
            .map(|(_, instance)| instance)
        else {
            return false;
        };
        if instance.holds_hide(visible, self.platform.drag_holds(window.window())) {
            debug!(
                window = entry.kind.name(),
                "a hide waits for the window's drag"
            );
            info!(target: "atria_test", event = "hide_deferred", window = entry.placement.layer.namespace.as_str());
            return false;
        }
        let step = step(
            instance.visible,
            instance.unmap.is_some(),
            visible,
            entry.placement.linger,
        );
        // a window hidden before its first frame has nothing to fade out: it goes at once
        // instead of mapping for the linger and drawing what was asked not to be seen
        let step = if step == Step::Linger
            && self
                .platform
                .frame_stats(window.window())
                .is_some_and(|stats| stats.shown_frame_ns.is_none())
        {
            Step::Hide
        } else {
            step
        };
        instance.visible = visible;
        instance.awaits_output &= visible;
        if step != Step::Nothing {
            info!(
                target: "atria_test",
                event = if visible { "shown" } else { "hidden" },
                window = entry.placement.layer.namespace.as_str(),
                step = ?step,
            );
        }
        if visible {
            argument.clone_into(&mut entry.argument);
            window.set_argument(argument);
            instance.hide_after.shown(wake.clone());
        } else {
            instance.hide_after.hidden();
        }
        if step == Step::Linger {
            instance.unmap = Some(start_linger(wake, entry.placement.linger));
        } else if matches!(step, Step::Show | Step::Restore) {
            instance.unmap = None;
        }
        match step {
            Step::Nothing => {}
            Step::Show => self.present_window(&**window, &entry.placement, key),
            Step::Restore => self.restore_window(&**window, &entry.placement, key),
            Step::Hide => hide(&**window, entry.kind.name()),
            Step::Linger => self.release(&**window, &entry.placement, key),
        }
        matches!(step, Step::Show | Step::Restore)
    }

    fn set_visible(
        &mut self,
        namespace: &str,
        output: Option<&str>,
        request: Visibility,
        argument: &str,
    ) -> bool {
        let mut found = false;
        let mut joined: Vec<(String, String, Option<String>)> = Vec::new();
        let mut entries = std::mem::take(&mut self.entries);
        for entry in &mut entries {
            if !entry.openable() || entry.placement.layer.namespace != namespace {
                continue;
            }
            let keys = entry.selected(output);
            if keys.is_empty() {
                continue;
            }
            found = true;
            let toggled_on = !keys.iter().any(|key| {
                entry
                    .instance(key.as_deref())
                    .is_some_and(|instance| instance.visible)
            });
            for key in keys {
                let visible = match request {
                    Visibility::Show => true,
                    Visibility::Hide => false,
                    Visibility::Toggle => toggled_on,
                };
                if self.set_instance(entry, key.as_deref(), visible, argument)
                    && !entry.placement.group.is_empty()
                {
                    joined.push((entry.placement.group.clone(), namespace.to_owned(), key));
                }
            }
        }
        self.entries = entries;
        self.sync_strips();
        for (group, shown, shown_on) in joined {
            let others = group_mates(
                self.entries.iter().flat_map(|entry| {
                    entry.instances.iter().map(|(key, instance)| {
                        (
                            entry.placement.layer.namespace.as_str(),
                            entry.placement.group.as_str(),
                            key.as_deref(),
                            instance.visible,
                        )
                    })
                }),
                &group,
                &shown,
                shown_on.as_deref(),
            );
            for (other, on) in others {
                debug!(group, shown, other, on, "hidden by its group");
                self.set_visible(&other, on.as_deref(), Visibility::Hide, "");
            }
        }
        if !found {
            debug!(
                namespace,
                "no window that starts hidden with this namespace"
            );
        }
        found
    }

    /// Unmaps the windows whose `linger` is over, and hides those whose `hide_after` is over as
    /// [`Self::hide`] does, and hides the windows whose hide waited for their drag, which ended.
    /// Call it after the wake set with [`Self::set_linger_wake`] went off.
    pub fn lingers_ended(&mut self) {
        let waited: Vec<(String, Option<String>)> = self
            .entries
            .iter_mut()
            .flat_map(|entry| {
                let namespace = entry.placement.layer.namespace.clone();
                entry
                    .instances
                    .iter_mut()
                    .filter_map(move |(key, instance)| {
                        std::mem::take(&mut instance.hide_deferred)
                            .then(|| (namespace.clone(), key.clone()))
                    })
            })
            .collect();
        for (namespace, output) in waited {
            self.hide(&namespace, output.as_deref());
        }
        let due: Vec<(String, Option<String>)> = self
            .entries
            .iter()
            .flat_map(|entry| {
                entry
                    .instances
                    .iter()
                    .filter(|(_, instance)| instance.hide_after.due())
                    .map(|(key, _)| (entry.placement.layer.namespace.clone(), key.clone()))
            })
            .collect();
        for (namespace, output) in due {
            self.hide(&namespace, output.as_deref());
        }
        for entry in &mut self.entries {
            for (key, instance) in &mut entry.instances {
                if instance
                    .unmap
                    .as_ref()
                    .is_some_and(|timer| !timer.running())
                {
                    instance.unmap = None;
                    if let Some(window) = entry.windows.get(key.as_deref()) {
                        hide(&**window, entry.kind.name());
                    }
                }
            }
        }
        self.sync_strips();
    }

    /// Takes keyboard and pointer input from a lingering window, so keystrokes and clicks go
    /// where they would after the hide, and tells it it's no longer asked to be visible.
    fn release(&self, window: &dyn ShellWindow, placement: &Placement, output: Option<&str>) {
        window.set_visible(false);
        let mut layer = placement_of(window, output).layer;
        layer.keyboard = KeyboardInteractivity::None;
        // the compositor gives a toplevel the keyboard: only its pointer input can be let go of
        let layer_released = match placement.role {
            WindowRole::Normal { .. } | WindowRole::Logic => Ok(()),
            WindowRole::Layer | WindowRole::Lock => self.platform.set_layer(window.window(), layer),
        };
        let released = layer_released.and(
            self.platform
                .set_input_region(window.window(), Some(Vec::new())),
        );
        if let Err(source) = released {
            error!(
                namespace = placement.layer.namespace,
                error = &source as &dyn std::error::Error,
                "releasing a lingering window"
            );
        }
    }

    /// Takes a lingering window back: its placement and input as it asks for now, visible again,
    /// without mapping it anew.
    fn restore_window(
        &self,
        window: &dyn ShellWindow,
        placement: &Placement,
        output: Option<&str>,
    ) {
        if self.place_window(window, placement, output) {
            window.set_visible(true);
        }
    }

    /// Everything but showing: output, settings, the runtime's preparation, the first-frame
    /// milestone log.
    fn prepare_window(&self, window: &dyn ShellWindow, output: Option<&Output>, name: &str) {
        if let Some(output) = output {
            window.set_output(output);
        }
        window.set_keyboard(
            self.platform.locks(),
            self.platform.modifiers(),
            self.platform.touch_typing(),
        );
        self.apply_settings(window);
        if let Some(prepare) = &self.prepare {
            prepare(window);
        }
        log_first_frame(
            &self.platform,
            window.window(),
            name,
            output.map(|output| output.name.as_str()),
            self.started,
        );
    }

    /// Makes `window` the lock window of `output` if its kind is one, as soon as it exists: a lock
    /// is refused while no window is.
    fn mark_lock(&self, window: &dyn ShellWindow, lock: bool, output: &str) {
        if lock && let Err(source) = self.platform.set_lock_output(window.window(), output) {
            error!(
                output,
                error = &source as &dyn std::error::Error,
                "making a lock window"
            );
        }
    }

    /// Shows the windows of `entry` that are asked to be on screen.
    fn present(&self, entry: &Entry) {
        for (output, window) in entry.visible_windows() {
            self.present_window(window, &entry.placement, output);
        }
    }

    /// The output `window` names (`LayerWindow.output`) when none of the platform's has that name.
    fn missing_output(&self, window: &dyn ShellWindow, output: Option<&str>) -> Option<String> {
        let wanted = placement_of(window, output).layer.output?;
        (!self
            .platform
            .outputs()
            .iter()
            .any(|known| known.name == wanted))
        .then_some(wanted)
    }

    /// Logs once, until the output exists, that a window waits for it.
    fn wait_for(&self, output: &str) {
        if self.waiting.borrow_mut().insert(output.to_owned()) {
            info!(output, "a window waits hidden for its output");
        }
    }

    /// Maps `window`, unless the output it names doesn't exist: it waits hidden, and
    /// [`Self::outputs_changed`] maps it when the output appears.
    fn present_window(
        &self,
        window: &dyn ShellWindow,
        placement: &Placement,
        output: Option<&str>,
    ) {
        if let Some(missing) = self.missing_output(window, output) {
            // noted, so that `placements_changed` sees the window's output change to one that exists
            self.note_placed(window, output);
            self.wait_for(&missing);
            return;
        }
        if !self.place_window(window, placement, output) {
            return;
        }
        let on_screen = placement.is_lock()
            || on_screen(
                self.lock_active(),
                &self.output_names(),
                &self.powered_off,
                output,
            );
        window.set_shown(on_screen);
        if let Err(source) = window.window().show() {
            error!(
                namespace = placement.layer.namespace,
                error = &source as &dyn std::error::Error,
                "showing a window"
            );
        }
    }

    /// Records the placement `window` asks for now as the one it was last placed with, and returns
    /// it.
    fn note_placed(&self, window: &dyn ShellWindow, output: Option<&str>) -> Placement {
        let live = placement_of(window, output);
        self.placed.borrow_mut().insert(key(window), live.clone());
        live
    }

    /// Gives `window` the layer surface (or toplevel), input region and idle inhibition it asks
    /// for now; `false` when the role couldn't be set.
    fn place_window(
        &self,
        window: &dyn ShellWindow,
        placement: &Placement,
        output: Option<&str>,
    ) -> bool {
        let live = self.note_placed(window, output);
        let region = match live.input {
            Input::All => None,
            Input::None | Input::Elements => Some(Vec::new()),
        };
        let input = self.platform.set_input_region(window.window(), region);
        if live.input == Input::Elements {
            window.window().request_redraw();
        }
        let idle = self
            .platform
            .set_idle_inhibit(window.window(), live.inhibit_idle);
        for source in [input.err(), idle.err()].into_iter().flatten() {
            error!(
                namespace = placement.layer.namespace,
                error = &source as &dyn std::error::Error,
                "placing a window"
            );
        }
        let placed = match live.role {
            WindowRole::Normal {
                floating,
                decorations,
            } => self.platform.set_toplevel(
                window.window(),
                ToplevelConfig {
                    app_id: live.layer.namespace,
                    floating,
                    decorations,
                },
            ),
            WindowRole::Layer | WindowRole::Lock => {
                self.platform.set_layer(window.window(), live.layer)
            }
            WindowRole::Logic => Ok(()),
        };
        if let Err(source) = placed {
            error!(
                namespace = placement.layer.namespace,
                error = &source as &dyn std::error::Error,
                "placing a window"
            );
            return false;
        }
        true
    }

    fn apply_settings(&self, window: &dyn ShellWindow) {
        let problems = window.set_settings(&self.settings, &self.settings_path);
        let dir = self.settings_path.parent().unwrap_or(Path::new(""));
        // a reload of the config and the settings together checks twice: say it once
        if self.report_settings.replace(false)
            && unreported(&mut self.reported.borrow_mut(), dir, &problems)
        {
            for problem in problems {
                // the file is still used: what doesn't fit is ignored
                let ignored = Diagnostic {
                    severity: Severity::Warning,
                    ..problem
                };
                warn!(
                    problem = %ignored.short(dir),
                    help = ignored.help.as_deref(),
                    "setting ignored"
                );
            }
        }
    }
}

/// Whether the problems differ from what `reported` holds, which then holds them. Compared as
/// the one-line text: an edit that moves bytes but not the line and column says nothing new.
fn unreported(reported: &mut Vec<String>, dir: &Path, problems: &[Diagnostic]) -> bool {
    let text: Vec<String> = problems.iter().map(|problem| problem.short(dir)).collect();
    if *reported == text {
        return false;
    }
    *reported = text;
    true
}

impl Drop for Surfaces {
    fn drop(&mut self) {
        self.clear();
    }
}

/// The windows `shown`, which was just shown on `shown_on` (`None`: the single window), hides:
/// the shown windows of `group` of other namespaces on the same output, as (namespace, output) from
/// the windows' (namespace, group, output, visible). A single window counts as on every output.
fn group_mates<'a>(
    windows: impl Iterator<Item = (&'a str, &'a str, Option<&'a str>, bool)>,
    group: &str,
    shown: &str,
    shown_on: Option<&str>,
) -> Vec<(String, Option<String>)> {
    let mut mates: Vec<(String, Option<String>)> = windows
        .filter(|&(namespace, window_group, output, visible)| {
            visible
                && window_group == group
                && namespace != shown
                && (shown_on.is_none() || output.is_none() || output == shown_on)
        })
        .map(|(namespace, _, output, _)| (namespace.to_owned(), output.map(str::to_owned)))
        .collect();
    mates.dedup();
    mates
}

/// Whether a window on `output` (`None`: any) is on a powered output, given the names of all
/// `outputs` and of those `powered_off`. Without outputs there is nothing to power off.
fn powered(outputs: &[String], powered_off: &[String], output: Option<&str>) -> bool {
    match output {
        Some(output) => !powered_off.iter().any(|off| off == output),
        None => outputs.is_empty() || outputs.iter().any(|output| !powered_off.contains(output)),
    }
}

/// Whether a window other than a lock window is on screen: its output is powered, and the session
/// isn't locked, which leaves the compositor showing the lock windows only.
fn on_screen(
    locked: bool,
    outputs: &[String],
    powered_off: &[String],
    output: Option<&str>,
) -> bool {
    !locked && powered(outputs, powered_off, output)
}

/// The windows whose powered state differs between `before` and `after`, with their new state.
fn power_changes<'a, W>(
    windows: impl Iterator<Item = (Option<&'a str>, W)>,
    outputs: &[String],
    before: &[String],
    after: &[String],
) -> Vec<(W, bool)> {
    windows
        .filter_map(|(output, window)| {
            let now = powered(outputs, after, output);
            (powered(outputs, before, output) != now).then_some((window, now))
        })
        .collect()
}

/// Whether the output `wanted` (`None`: any) is among the `known` ones.
fn exists<'a>(wanted: Option<&str>, mut known: impl Iterator<Item = &'a str>) -> bool {
    wanted.is_none_or(|wanted| known.any(|name| name == wanted))
}

/// The placement `window` asks for now: on `output` for a per-output window, on the output it
/// names, if any, for another.
fn placement_of(window: &dyn ShellWindow, output: Option<&str>) -> Placement {
    let mut placement = window.placement();
    if let Some(output) = output {
        placement.layer.output = Some(output.to_owned());
    }
    placement
}

/// A shown window's key in [`Surfaces::placed`]: its Slint window's address, stable while shown.
fn key(window: &dyn ShellWindow) -> usize {
    std::ptr::from_ref(window.window()).addr()
}

fn start_linger(wake: Option<Rc<dyn Fn()>>, linger: Duration) -> slint::Timer {
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::SingleShot, linger, move || {
        if let Some(wake) = &wake {
            wake();
        }
    });
    timer
}

/// The countdown from the last show of a window to its hide ([`Placement::hide_after`]): one timer,
/// only while one is pending.
struct Countdown {
    after: Duration,
    timer: Option<slint::Timer>,
}

impl Countdown {
    fn new(after: Duration) -> Self {
        Self { after, timer: None }
    }

    /// A show: starts the countdown, or starts it again. `wake` is told when it ends. Nothing for
    /// a window that never hides itself.
    fn shown(&mut self, wake: Option<Rc<dyn Fn()>>) {
        self.timer = (!self.after.is_zero()).then(|| start_linger(wake, self.after));
    }

    /// Any hide: ends the countdown.
    fn hidden(&mut self) {
        self.timer = None;
    }

    /// Whether the countdown has run out.
    fn due(&self) -> bool {
        self.timer.as_ref().is_some_and(|timer| !timer.running())
    }
}

fn create(kind: &dyn WindowKind) -> Option<Rc<dyn ShellWindow>> {
    kind.create()
        .inspect_err(|source| {
            error!(
                window = kind.name(),
                error = source as &dyn std::error::Error,
                "creating a window"
            );
        })
        .ok()
}

fn hide(window: &dyn ShellWindow, name: &str) {
    window.set_shown(false);
    if let Err(source) = window.window().hide() {
        error!(
            window = name,
            error = &source as &dyn std::error::Error,
            "hiding a window"
        );
    }
    window.unmapped();
}

/// Logs the window's first frame as a startup milestone.
fn log_first_frame(
    platform: &Handle,
    window: &slint::Window,
    name: &str,
    output: Option<&str>,
    started: Instant,
) {
    let name = name.to_owned();
    let output = output.map(str::to_owned);
    let installed = platform.on_first_frame(window, move || {
        info!(
            window = name,
            output,
            elapsed_ms = started.elapsed().as_millis(),
            "first frame"
        );
    });
    if let Err(source) = installed {
        debug!(
            error = &source as &dyn std::error::Error,
            "no first-frame milestone for this window"
        );
    }
}

/// A refusal with `message` for an unknown `name`: hints with the closest of `known`, and where
/// to look; `none` says what exists when `known` is empty.
fn unknown(code: ErrorCode, message: &str, name: &str, known: &[String], none: &str) -> Refusal {
    let mut refusal = Refusal::new(code, message);
    let close = closest(name, known);
    if !close.is_empty() {
        let names: Vec<String> = close.iter().map(|name| format!("`{name}`")).collect();
        refusal = refusal.hint(format!("did you mean {}?", names.join(" or ")));
    } else if known.is_empty() {
        refusal = refusal.hint(format!("the shell has {none}"));
    }
    refusal.hint("`atria msg list` shows what the shell offers")
}

/// Up to three of `known` within a few edits of `name`, closest first.
fn closest<'a>(name: &str, known: &'a [String]) -> Vec<&'a str> {
    let limit = (name.chars().count() / 3).max(2);
    let mut near: Vec<(usize, &str)> = known
        .iter()
        .map(|candidate| (edit_distance(name, candidate), candidate.as_str()))
        .filter(|(distance, _)| *distance <= limit)
        .collect();
    near.sort_unstable();
    near.dedup_by_key(|(_, candidate)| *candidate);
    near.into_iter().take(3).map(|(_, name)| name).collect()
}

/// The Levenshtein distance between `a` and `b`.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut diagonal = row.first().copied().unwrap_or(0);
        if let Some(first) = row.first_mut() {
            *first = i + 1;
        }
        for (j, y) in b.iter().enumerate() {
            let above = row.get(j + 1).copied().unwrap_or(0);
            let left = row.get(j).copied().unwrap_or(0);
            let cost = usize::from(x != *y);
            if let Some(cell) = row.get_mut(j + 1) {
                *cell = (diagonal + cost).min(above + 1).min(left + 1);
            }
            diagonal = above;
        }
    }
    row.last().copied().unwrap_or(0)
}

/// What `layer` asks the compositor for a surface of logical `size`.
fn layer_placement(layer: &LayerConfig, size: (u32, u32)) -> ipc::Placement {
    ipc::Placement {
        anchors: ipc::Anchors {
            top: layer.anchor.top,
            bottom: layer.anchor.bottom,
            left: layer.anchor.left,
            right: layer.anchor.right,
        },
        margins: ipc::Margins {
            top: layer.margins.top,
            right: layer.margins.right,
            bottom: layer.margins.bottom,
            left: layer.margins.left,
        },
        exclusive_zone: layer.exclusive_zone.value(layer.anchor, size),
    }
}

/// A non-negative size or scale, rounded; 0 for anything that isn't one.
fn round_u32(value: f32) -> u32 {
    if value.is_finite() && value > 0.0 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked above; `as` saturates at u32::MAX"
        )]
        let rounded = value.round() as u32;
        rounded
    } else {
        0
    }
}

fn micros(time: Duration) -> u64 {
    u64::try_from(time.as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).into()).collect()
    }

    fn power(
        windows: &[(Option<&'static str>, &'static str)],
        before: &[&str],
        after: &[&str],
    ) -> Vec<(&'static str, bool)> {
        let outputs = names(&["A", "B"]);
        power_changes(
            windows.iter().map(|(output, id)| (*output, *id)),
            &outputs,
            &names(before),
            &names(after),
        )
    }

    #[test]
    fn a_bad_value_that_moves_bytes_but_not_its_line_is_reported_once() {
        let problem = |start, message: &str| {
            Diagnostic::error(message).at(atria_core::Span {
                path: "/c/settings.toml".into(),
                place: Some(atria_core::Place {
                    start,
                    end: start + 5,
                    line: 2,
                    column: 8,
                    end_line: 2,
                    end_column: 13,
                }),
            })
        };
        let mut reported = Vec::new();
        let dir = Path::new("/c");
        let first = [problem(20, "`x` expects a number")];
        assert!(unreported(&mut reported, dir, &first));
        // a longer value on the line above: same line and column, other bytes
        let moved = [problem(24, "`x` expects a number")];
        assert!(!unreported(&mut reported, dir, &moved));
        let other = [problem(24, "`y` expects a number")];
        assert!(unreported(&mut reported, dir, &other));
        assert_eq!(reported, ["settings.toml:2:8: error: `y` expects a number"]);
    }

    #[test]
    fn a_change_of_shown_while_that_came_back_asks_for_nothing() {
        assert_matches!(following(false, Some(true)), Some(Visibility::Show));
        assert_matches!(following(true, Some(false)), Some(Visibility::Hide));
        // false and true again before the command ran: the shown window stays
        assert!(following(true, Some(true)).is_none());
        assert!(following(false, Some(false)).is_none());
        assert!(following(true, None).is_none());
    }

    #[test]
    fn a_hide_waits_while_the_window_holds_a_drag_and_the_last_request_wins() {
        let mut shown = Instance::new(true, Duration::ZERO);
        // no drag: the hide goes through, with nothing remembered
        assert!(!shown.holds_hide(false, false));
        assert!(!shown.hide_deferred);
        // a drag: the hide waits, again and again
        assert!(shown.holds_hide(false, true));
        assert!(shown.holds_hide(false, true));
        assert!(shown.hide_deferred);
        // a show before the drag ends cancels it, and a later hide waits again
        assert!(!shown.holds_hide(true, true));
        assert!(!shown.hide_deferred);
        assert!(shown.holds_hide(false, true));
        assert!(shown.hide_deferred);
    }

    #[test]
    fn a_window_that_is_not_asked_to_be_visible_has_no_hide_to_wait_for() {
        let mut hidden = Instance::new(false, Duration::ZERO);
        assert!(!hidden.holds_hide(false, true));
        assert!(!hidden.hide_deferred);
        // and a show of it is a show
        assert!(!hidden.holds_hide(true, true));
    }

    const LINGER: Duration = Duration::from_millis(140);

    fn placement(role: WindowRole) -> Placement {
        Placement {
            layer: LayerConfig::default(),
            per_output: false,
            starts_hidden: false,
            input: Input::All,
            inhibit_idle: false,
            linger: Duration::ZERO,
            hide_after: Duration::ZERO,
            reveal_edge: 0,
            group: String::new(),
            role,
        }
    }

    const NORMAL: WindowRole = WindowRole::Normal {
        floating: false,
        decorations: Decorations::Client,
    };

    /// A window that declares `declares` and answers with its own name.
    struct Fake {
        id: usize,
        declares: &'static str,
    }

    impl Callable for Fake {
        fn is(&self, id: WindowId) -> bool {
            WindowId(self.id) == id
        }
    }

    impl Fake {
        fn call(&self, name: &str) -> Option<Result<String, Refusal>> {
            (name == self.declares).then(|| Ok(format!("window {}", self.id)))
        }
    }

    fn fake(id: usize) -> Fake {
        Fake {
            id,
            declares: "tray-menu-requested",
        }
    }

    fn per_output(windows: [(&str, Fake); 2]) -> Windows<Fake> {
        Windows::PerOutput(
            windows
                .into_iter()
                .map(|(output, window)| (output.to_owned(), window))
                .collect(),
        )
    }

    /// Two bars, 1 on output "A" and 2 on "B", and a lock window, 3.
    fn bars_and_a_lock() -> [(bool, Windows<Fake>); 2] {
        [
            (false, per_output([("A", fake(1)), ("B", fake(2))])),
            (true, Windows::Single(fake(3))),
        ]
    }

    fn run(
        kinds: &[(bool, Windows<Fake>)],
        focused: Option<&str>,
        lock_windows_only: bool,
        reply_to: Option<usize>,
    ) -> Result<Option<Answer>, Refusal> {
        dispatch(
            kinds.iter().map(|(lock, windows)| (*lock, windows)),
            focused,
            lock_windows_only,
            reply_to.map(WindowId),
            &mut |window| window.call("tray-menu-requested"),
        )
    }

    fn heard(result: Result<Option<Answer>, Refusal>) -> Option<String> {
        result.ok().flatten().map(|answer| answer.text)
    }

    /// A window whose handler answers its text.
    struct Says(&'static str);

    impl Callable for Says {
        fn is(&self, _: WindowId) -> bool {
            false
        }
    }

    fn answers(says: &[&'static str]) -> Answer {
        let kinds: Vec<(bool, Windows<Says>)> = says
            .iter()
            .map(|text| (false, Windows::Single(Says(text))))
            .collect();
        dispatch(
            kinds.iter().map(|(lock, windows)| (*lock, windows)),
            None,
            false,
            None,
            &mut |window| Some(Ok(window.0.to_owned())),
        )
        .ok()
        .flatten()
        .unwrap_or(Answer {
            text: String::new(),
            accepted: false,
        })
    }

    #[test]
    fn an_accept_from_any_kind_takes_the_event_and_the_first_answer_stays_the_text() {
        assert!(!answers(&["", "reject"]).accepted);
        let taken = answers(&["reject", "accept"]);
        assert!(taken.accepted, "the second kind accepted");
        assert_eq!(taken.text, "reject");
        assert!(answers(&["accept", ""]).accepted);
    }

    #[test]
    fn an_event_nobody_asked_for_runs_on_the_focused_output() {
        let kinds = bars_and_a_lock();
        assert_eq!(
            heard(run(&kinds, Some("B"), false, None)).as_deref(),
            Some("window 2")
        );
        assert_eq!(
            heard(run(&kinds, None, false, None)).as_deref(),
            Some("window 1"),
            "the first without a focus"
        );
    }

    #[test]
    fn a_call_while_locked_visits_the_lock_windows_only_so_no_other_window_is_held() {
        let kinds = bars_and_a_lock();
        let mut visited = Vec::new();
        let answer = dispatch(
            kinds.iter().map(|(lock, windows)| (*lock, windows)),
            Some("A"),
            true,
            None,
            &mut |window| {
                visited.push(window.id);
                window.call("tray-menu-requested")
            },
        );
        assert_eq!(heard(answer).as_deref(), Some("window 3"));
        assert_eq!(visited, [3], "`hidden_targets` asks only these");
    }

    #[test]
    fn a_reply_runs_in_the_window_that_called_and_in_no_other() {
        let kinds = bars_and_a_lock();
        assert_eq!(
            heard(run(&kinds, Some("A"), false, Some(2))).as_deref(),
            Some("window 2"),
            "not the focused output's bar"
        );
        assert_eq!(
            heard(run(&kinds, Some("B"), false, Some(3))).as_deref(),
            Some("window 3")
        );
    }

    #[test]
    fn a_reply_falls_back_when_its_window_is_gone_or_declares_nothing() {
        let mut kinds = bars_and_a_lock();
        assert_eq!(
            heard(run(&kinds, Some("B"), false, Some(99))).as_deref(),
            Some("window 2"),
            "gone"
        );
        kinds[0].1 = per_output([
            ("A", fake(1)),
            (
                "B",
                Fake {
                    id: 2,
                    declares: "other",
                },
            ),
        ]);
        assert_eq!(
            heard(run(&kinds, Some("A"), false, Some(2))).as_deref(),
            Some("window 1"),
            "declares nothing"
        );
    }

    #[test]
    fn while_locked_only_lock_windows_run_a_reply() {
        let kinds = bars_and_a_lock();
        assert_eq!(
            heard(run(&kinds, Some("B"), true, Some(1))).as_deref(),
            Some("window 3"),
            "a bar that called is not asked"
        );
        assert_eq!(
            heard(run(&kinds[..1], Some("B"), true, Some(1))),
            None,
            "and nothing else runs"
        );
    }

    #[test]
    fn a_logic_window_counts_while_locked_beside_the_lock_windows() {
        assert!(placement(WindowRole::Lock).counts_while_locked());
        assert!(placement(WindowRole::Logic).counts_while_locked());
        assert!(!placement(WindowRole::Layer).counts_while_locked());
        assert!(!placement(NORMAL).counts_while_locked());
        assert!(!placement(WindowRole::Logic).is_lock());
    }

    #[test]
    fn while_locked_an_input_event_reaches_lock_windows_and_any_other_a_logic_window_too() {
        let reached = |input| {
            let kinds = [
                (WindowRole::Lock, 3),
                (WindowRole::Logic, 4),
                (WindowRole::Layer, 1),
            ]
            .map(|(role, id)| {
                (
                    placement(role).hears_while_locked(input),
                    Windows::Single(fake(id)),
                )
            });
            let mut ids = Vec::new();
            dispatch(
                kinds.iter().map(|(hears, windows)| (*hears, windows)),
                None,
                true,
                None,
                &mut |window| {
                    ids.push(window.id);
                    window.call("tray-menu-requested")
                },
            )
            .unwrap();
            ids
        };
        assert_eq!(reached(true), [3]);
        assert_eq!(reached(false), [3, 4]);
    }

    #[test]
    fn only_the_lock_role_is_a_lock_window() {
        assert!(placement(WindowRole::Lock).is_lock());
        assert!(!placement(WindowRole::Layer).is_lock());
        assert!(!placement(NORMAL).is_lock());
    }

    #[test]
    fn a_window_is_a_layer_surface_unless_its_role_says_otherwise() {
        assert_eq!(WindowRole::default(), WindowRole::Layer);
    }

    #[test]
    fn a_change_of_what_a_normal_window_asks_is_a_changed_placement() {
        // `placements_changed` places a shown window again when its placement differs
        let tiled = placement(NORMAL);
        let floating = placement(WindowRole::Normal {
            floating: true,
            decorations: Decorations::Client,
        });
        let decorated = placement(WindowRole::Normal {
            floating: false,
            decorations: Decorations::Server,
        });
        assert_ne!(tiled, floating);
        assert_ne!(tiled, decorated);
        assert_ne!(tiled, placement(WindowRole::Layer));
        assert_eq!(tiled, placement(NORMAL));
    }

    #[test]
    fn a_change_of_what_show_and_hide_read_places_nothing_again() {
        let placed = placement(WindowRole::Layer);
        let changed = Placement {
            starts_hidden: true,
            per_output: !placed.per_output,
            linger: LINGER,
            hide_after: Duration::from_secs(3),
            ..placed.clone()
        };
        assert_ne!(placed, changed);
        assert!(placed.same_surface(&changed));
        let moved = Placement {
            inhibit_idle: !placed.inhibit_idle,
            ..placed.clone()
        };
        assert!(!placed.same_surface(&moved));
        assert!(!placed.same_surface(&placement(NORMAL)));
    }

    #[test]
    fn hiding_without_a_linger_unmaps_at_once() {
        assert_eq!(step(true, false, false, Duration::ZERO), Step::Hide);
        assert_eq!(step(false, false, true, Duration::ZERO), Step::Show);
    }

    #[test]
    fn hiding_with_a_linger_lingers() {
        assert_eq!(step(true, false, false, LINGER), Step::Linger);
    }

    #[test]
    fn showing_during_the_linger_restores_without_a_remap() {
        assert_eq!(step(false, true, true, LINGER), Step::Restore);
    }

    #[test]
    fn hiding_during_the_linger_changes_nothing() {
        assert_eq!(step(false, true, false, LINGER), Step::Nothing);
    }

    #[test]
    fn asking_for_what_is_already_so_changes_nothing() {
        assert_eq!(step(true, false, true, LINGER), Step::Nothing);
        assert_eq!(step(false, false, false, LINGER), Step::Nothing);
    }

    #[test]
    fn a_per_output_window_follows_its_own_output() {
        let windows = [(Some("A"), "a"), (Some("B"), "b")];
        assert_eq!(power(&windows, &[], &["A"]), [("a", false)]);
        assert_eq!(power(&windows, &["A"], &[]), [("a", true)]);
        assert_eq!(power(&windows, &["A"], &["A"]), []);
    }

    #[test]
    fn a_window_on_no_particular_output_follows_any_output() {
        let windows = [(None, "single")];
        assert_eq!(power(&windows, &[], &["A"]), []);
        assert_eq!(power(&windows, &["A"], &["A", "B"]), [("single", false)]);
        assert_eq!(power(&windows, &["A", "B"], &["B"]), [("single", true)]);
    }

    #[test]
    fn a_locked_session_shows_no_window_but_the_lock_windows() {
        let outputs = names(&["A", "B"]);
        assert!(on_screen(false, &outputs, &[], Some("A")));
        assert!(!on_screen(true, &outputs, &[], Some("A")));
        assert!(!on_screen(true, &outputs, &[], None));
        assert!(!on_screen(false, &outputs, &names(&["A"]), Some("A")));
        assert!(on_screen(false, &outputs, &names(&["A"]), Some("B")));
    }

    #[test]
    fn an_output_named_by_a_window_exists_or_the_window_names_none() {
        let known = ["A", "B"];
        assert!(exists(None, known.into_iter()));
        assert!(exists(Some("B"), known.into_iter()));
        assert!(!exists(Some("C"), known.into_iter()));
        assert!(!exists(Some("A"), std::iter::empty()));
    }

    #[test]
    fn without_outputs_nothing_is_powered_off() {
        assert!(powered(&[], &names(&["A"]), None));
        assert!(powered(&names(&["A"]), &[], None));
    }

    #[test]
    fn showing_a_window_hides_the_shown_windows_of_its_group_and_no_others() {
        let windows = [
            ("panel", "overlay", None, true),
            ("launcher", "overlay", None, false),
            ("menu", "overlay", None, true),
            ("osd", "", None, true),
            ("other", "elsewhere", None, true),
        ];
        let others = |shown| -> Vec<String> {
            group_mates(windows.into_iter(), "overlay", shown, None)
                .into_iter()
                .map(|(namespace, _)| namespace)
                .collect()
        };
        assert_eq!(others("launcher"), ["panel", "menu"]);
        assert_eq!(others("panel"), ["menu"], "not itself");
    }

    #[test]
    fn showing_a_window_on_an_output_hides_its_group_on_that_output_only() {
        let windows = [
            ("panel", "overlay", Some("A"), true),
            ("panel", "overlay", Some("B"), true),
            ("menu", "overlay", Some("A"), true),
            ("menu", "overlay", Some("B"), false),
            ("dialog", "overlay", None, true),
        ];
        let on = |output| group_mates(windows.into_iter(), "overlay", "launcher", output);
        assert_eq!(
            on(Some("A")),
            [
                ("panel".to_owned(), Some("A".to_owned())),
                ("menu".to_owned(), Some("A".to_owned())),
                ("dialog".to_owned(), None),
            ],
            "the other output's panel stays, a single window counts as on every output"
        );
        assert_eq!(
            on(None).len(),
            4,
            "a single window shown hides the group everywhere"
        );
    }

    #[test]
    fn a_request_for_an_output_selects_its_instance_and_a_single_window_on_it() {
        assert!(selects(Some("A"), None, None));
        assert!(selects(Some("A"), None, Some("A")));
        assert!(!selects(Some("B"), None, Some("A")));
        assert!(
            selects(None, Some("A"), Some("A")),
            "a single window that names it"
        );
        assert!(!selects(None, None, Some("A")));
        assert!(selects(None, None, None));
    }

    #[test]
    fn a_window_made_later_starts_by_its_own_condition_or_by_its_kind() {
        assert!(
            starts_visible(Some(true), true, None, &[]),
            "lock while locked"
        );
        assert!(
            !starts_visible(Some(false), false, None, &[true]),
            "lock while not"
        );
        assert!(
            starts_visible(None, false, None, &[]),
            "a window that starts shown"
        );
        assert!(
            starts_visible(None, true, Some(true), &[false]),
            "its condition holds"
        );
        assert!(
            !starts_visible(None, true, Some(false), &[true]),
            "its condition doesn't"
        );
        assert!(
            starts_visible(None, true, None, &[true, true]),
            "every instance is shown"
        );
        assert!(
            !starts_visible(None, true, None, &[true, false]),
            "one of them is not"
        );
        assert!(!starts_visible(None, true, None, &[]), "none is");
    }

    #[test]
    fn edit_distance_counts_single_edits() {
        assert_eq!(edit_distance("", ""), 0);
        assert_eq!(edit_distance("abc", "abc"), 0);
        assert_eq!(edit_distance("abc", ""), 3);
        assert_eq!(edit_distance("volume", "volumes"), 1);
        assert_eq!(edit_distance("kitten", "sitting"), 3);
    }

    #[test]
    fn the_closest_names_come_first() {
        let known = names(&["volume-set", "volume-up", "toggle-panel", "volume-set"]);
        assert_eq!(closest("volume-st", &known), ["volume-set", "volume-up"]);
        assert_eq!(closest("volume-u", &known), ["volume-up"]);
        assert_eq!(closest("something-else", &known), [] as [&str; 0]);
        assert_eq!(closest("x", &[]), [] as [&str; 0]);
    }

    #[test]
    fn an_unknown_name_gets_hints() {
        let known = names(&["volume-set", "toggle-panel"]);
        let close = unknown(
            ErrorCode::UnknownHandler,
            "no handler `volum-set`",
            "volum-set",
            &known,
            "no handlers",
        );
        assert_eq!(close.message, "no handler `volum-set`");
        assert_eq!(close.code, ErrorCode::UnknownHandler);
        assert_eq!(
            close.hints,
            [
                "did you mean `volume-set`?",
                "`atria msg list` shows what the shell offers"
            ]
        );
        let far = unknown(
            ErrorCode::UnknownHandler,
            "no handler `zzzzzz`",
            "zzzzzz",
            &known,
            "no handlers",
        );
        assert_eq!(far.hints.len(), 1);
        let none = unknown(
            ErrorCode::UnknownHandler,
            "no handler `a`",
            "a",
            &[],
            "no handlers",
        );
        assert_eq!(none.hints[0], "the shell has no handlers");
    }

    mod countdown {
        use std::cell::Cell;

        use super::super::*;

        const AFTER: Duration = Duration::from_millis(1500);

        type Woken = (Option<Rc<dyn Fn()>>, Rc<Cell<u32>>);

        fn wake() -> Woken {
            let woken = Rc::new(Cell::new(0));
            let count = Rc::clone(&woken);
            let wake: Rc<dyn Fn()> = Rc::new(move || count.update(|n| n + 1));
            (Some(wake), woken)
        }

        fn pass(time: Duration) {
            i_slint_backend_testing::mock_elapsed_time(time);
        }

        #[test]
        fn a_show_runs_out_after_the_duration() {
            i_slint_backend_testing::init_no_event_loop();
            let (wake, woken) = wake();
            let mut countdown = Countdown::new(AFTER);
            countdown.shown(wake);
            pass(Duration::from_millis(1400));
            assert!(!countdown.due());
            pass(Duration::from_millis(200));
            assert!(countdown.due());
            assert_eq!(woken.get(), 1);
        }

        #[test]
        fn a_second_show_starts_it_again() {
            i_slint_backend_testing::init_no_event_loop();
            let (wake, woken) = wake();
            let mut countdown = Countdown::new(AFTER);
            countdown.shown(wake.clone());
            pass(Duration::from_millis(1000));
            countdown.shown(wake);
            pass(Duration::from_millis(1000));
            assert!(!countdown.due(), "1000 ms after the second show");
            pass(Duration::from_millis(600));
            assert!(countdown.due());
            assert_eq!(woken.get(), 1, "the first countdown never ended");
        }

        #[test]
        fn a_hide_cancels_it() {
            i_slint_backend_testing::init_no_event_loop();
            let (wake, woken) = wake();
            let mut countdown = Countdown::new(AFTER);
            countdown.shown(wake);
            pass(Duration::from_millis(1000));
            countdown.hidden();
            pass(Duration::from_secs(10));
            assert!(!countdown.due());
            assert_eq!(woken.get(), 0);
        }

        #[test]
        fn zero_never_hides() {
            i_slint_backend_testing::init_no_event_loop();
            let (wake, woken) = wake();
            let mut countdown = Countdown::new(Duration::ZERO);
            countdown.shown(wake);
            pass(Duration::from_secs(3600));
            assert!(!countdown.due());
            assert_eq!(woken.get(), 0);
        }
    }
}
