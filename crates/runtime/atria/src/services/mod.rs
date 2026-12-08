//! The services as the windows meet them, on the UI thread: which run, what each window does with
//! their globals, and what their state shows.
//!
//! - **Lifetime by reference:** a service runs while a loaded window definition references one of
//!   its globals (its code, or a handler of its events), or the runtime needs it
//!   ([`Needed`]): always, or while the config has a window of a kind. Each service follows a
//!   [`Lifecycle`], so a start during a stop waits for the stop.
//! - **Demand:** each window's [`Use`] of a global counts what its bindings read and ask; the
//!   counting windows' uses join into the service's demand through its definition, sent on
//!   change. A reload holds the demand from before the swap until the new windows have settled,
//!   so a service the new windows want as the old did hears nothing.
//! - **Publishing:** a snapshot is shown through each global's view, with the global's contexts
//!   ([`Shared`]), into the common properties every window's copy is linked to ([`Linked`]); the
//!   answers of the queries asked wake the bindings whose answer changed, and every state wakes
//!   the bindings of the functions over it.
//! - **Calls:** each window's callbacks reach the service: actions to its mailbox, after the
//!   window's demand, and asks, functions and probes answered on the UI thread.
//! - **Script globals** ([`scripts`]) follow the same demand rule: a config's own global filled by
//!   a program, which runs while a counting window reads or asks it.

pub(crate) mod convert;
pub(crate) mod demand;
pub(crate) mod hold;
pub(crate) mod linked;
pub(crate) mod lists;
pub(crate) mod live;
pub(crate) mod scripts;

#[cfg(test)]
pub(crate) mod tests;

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use atria_core::actor::{ActionKind, Demand};
use atria_core::definition::{
    ActionDef, AnyQuery, AttemptKey, AttemptValue, Callable, Color, Contexts, Definition, Demanded,
    GlobalDef, Needed, PropertyId, Shared as Why, Shown, TargetValue, Value, Wants,
    availability_value,
};
use atria_core::runtime::{Attempts, Began, Call, Lifecycle, Step, Tables};
use atria_core::{Availability, UnavailableReason};
use atria_framework::{WindowId, WindowRole};
use atria_ipc as ipc;
use i_slint_core::Property;
use slint::ComponentHandle as _;
use slint_interpreter::{ComponentDefinition, ComponentInstance};
use tracing::{debug, error, info, warn};

use crate::bridge::{Globals, layout_origin};
use crate::commands::{Command, Commands};
use crate::registry::Registry;
pub(crate) use demand::{Held, Read, Use};
pub(crate) use hold::{CALL_BOUND, Hold};
use linked::Linked;
pub(crate) use live::{Latest, Live, Tell, Update};

/// Where a window's action that starts or raises an application gets its xdg-activation token.
pub(crate) trait Activation {
    /// Asks the compositor for a token for `window`, and hands it, or `None`, to `done`.
    fn request(&self, window: &slint::Window, done: Box<dyn FnOnce(Option<String>)>);
}

/// An event on its way to a window: the handler, its arguments, and the window it answers.
#[derive(Debug)]
pub(crate) struct Delivery {
    /// The handler, `<global>-<event>`.
    pub(crate) name: String,
    /// Its arguments.
    pub(crate) arguments: Vec<slint_interpreter::Value>,
    /// The window that last called an action of the global, for an event that answers it.
    pub(crate) reply_to: Option<WindowId>,
    /// Whether it is someone's input at a device.
    pub(crate) input: bool,
}

/// The services, shared by every window kind. UI thread.
#[derive(Clone)]
pub(crate) struct Services(Rc<Inner>);

struct Inner {
    registry: Rc<Registry>,
    /// Where services start; `None` for windows that only check a config, whose services never
    /// start.
    spawner: Option<atria_core::runtime::Services>,
    commands: Commands,
    entries: RefCell<Vec<Entry>>,
    /// What each global showed last, by global.
    shown: RefCell<HashMap<&'static str, Shown>>,
    /// Why each global with availability shows itself unavailable though its service runs, by
    /// global ([`Project::unavailable`](atria_core::definition::Project::unavailable)).
    narrowed: RefCell<HashMap<&'static str, Option<UnavailableReason>>>,
    /// What each global's view and functions share, made at its first show or call.
    shared: RefCell<HashMap<&'static str, Rc<Shared>>>,
    /// The window that last called an action of each global.
    callers: RefCell<HashMap<&'static str, WindowId>>,
    linked: Linked,
    /// While set, the joined demand isn't sent: a reload's windows are being swapped.
    frozen: Cell<bool>,
    /// The number of the latest freeze: only its thaw ends the hold, so a reload that follows
    /// another before its windows drew keeps the demand held until its own windows did.
    freezes: Cell<u64>,
    /// Whether a [`Command::Walk`] is queued.
    walk_queued: Cell<bool>,
    /// The globals the loaded window definitions reference.
    referenced: RefCell<BTreeSet<&'static str>>,
    /// Each loaded window definition's name, with the globals it references.
    definitions: RefCell<Vec<(String, BTreeSet<&'static str>)>>,
    /// What `msg status` and `stats` say of each global.
    counts: RefCell<HashMap<&'static str, Counts>>,
    /// The kinds of the loaded config's windows (`LockWindow`, …).
    kinds: RefCell<BTreeSet<&'static str>>,
    activation: RefCell<Option<Rc<dyn Activation>>>,
    /// The services with an action that waits for its activation token, each with the actions
    /// sent after it, which wait too: a service gets its actions in the order they were sent.
    activating: RefCell<HashMap<usize, VecDeque<Queued>>>,
    /// The loaded config's script globals, whose service indexes follow the registry's.
    scripts: scripts::Scripts,
    /// The holds that end once the commands queued before them are handled, by number.
    releasing: RefCell<HashMap<u64, Hold>>,
    /// The number of the latest of them.
    releases: Cell<u64>,
}

/// One registered service on the UI thread.
struct Entry {
    life: Lifecycle,
    /// The current run's number: what an earlier run tells once a newer one has started is
    /// dropped.
    run: u64,
    live: Option<Box<dyn Live>>,
    /// The windows' uses of the service's globals.
    uses: Vec<Weak<Use>>,
    /// The demand the service heard last.
    sent: Option<Demand<Wants, AnyQuery>>,
    /// How often its demand changed, for tests and stats.
    changes: u64,
    /// The availability its globals show.
    shown: Option<Availability>,
    /// What it published last, as shown.
    latest: Option<Latest>,
    /// How its actions' attempts went: shared with the service's queue and its runs.
    attempts: Arc<Attempts>,
    /// The attempts the windows watch now.
    watched: Vec<AttemptKey>,
    /// Ends the calls that wait for the service past its bound.
    wait_timer: slint::Timer,
}

impl Entry {
    fn new(attempts: Arc<Attempts>) -> Self {
        Self {
            life: Lifecycle::default(),
            run: 0,
            live: None,
            uses: Vec::new(),
            sent: None,
            changes: 0,
            shown: None,
            latest: None,
            attempts,
            watched: Vec::new(),
            wait_timer: slint::Timer::default(),
        }
    }
}

impl Services {
    /// The services of `registry`, started on `spawner`, telling the UI thread through
    /// `commands`; none runs yet.
    pub(crate) fn new(
        registry: Rc<Registry>,
        spawner: atria_core::runtime::Services,
        commands: Commands,
    ) -> Self {
        Self::with(registry, Some(spawner), commands)
    }

    /// The services of `registry` for windows that only check a config: none ever starts.
    pub(crate) fn inert(registry: Rc<Registry>, commands: Commands) -> Self {
        Self::with(registry, None, commands)
    }

    fn with(
        registry: Rc<Registry>,
        spawner: Option<atria_core::runtime::Services>,
        commands: Commands,
    ) -> Self {
        let entries = (0..registry.len())
            .map(|index| {
                let wait = registry
                    .get(index)
                    .map_or(Duration::from_secs(10), |registered| {
                        registered.definition.wait
                    });
                let tell = commands.clone();
                Entry::new(Attempts::new(
                    wait,
                    Arc::new(move || tell.send(Command::Attempts(index))),
                ))
            })
            .collect();
        let scripts = scripts::Scripts::new(commands.clone(), spawner.clone(), registry.len());
        Self(Rc::new(Inner {
            registry,
            spawner,
            commands,
            entries: RefCell::new(entries),
            shown: RefCell::default(),
            narrowed: RefCell::default(),
            shared: RefCell::default(),
            callers: RefCell::default(),
            linked: Linked::default(),
            frozen: Cell::new(false),
            freezes: Cell::new(0),
            walk_queued: Cell::new(false),
            referenced: RefCell::default(),
            definitions: RefCell::default(),
            counts: RefCell::default(),
            kinds: RefCell::default(),
            activation: RefCell::new(None),
            activating: RefCell::default(),
            scripts,
            releasing: RefCell::default(),
            releases: Cell::new(0),
        }))
    }

    /// Where windows get activation tokens from.
    pub(crate) fn set_activation(&self, activation: Rc<dyn Activation>) {
        *self.0.activation.borrow_mut() = Some(activation);
    }

    /// The registry.
    pub(crate) fn registry(&self) -> &Rc<Registry> {
        &self.0.registry
    }

    /// The globals a window of `definition` references: what its code reaches, and the global
    /// of each event handler it declares. Globals the root doesn't export have mangled names in
    /// the interpreter; the generated root exports every global a config imports, so a name
    /// that is still unknown belongs to no service.
    pub(crate) fn references(&self, definition: &ComponentDefinition) -> References {
        let tables = self.0.registry.tables();
        let code: BTreeSet<&'static str> = definition
            .referenced_globals()
            .iter()
            .filter_map(|name| resolve(tables, name))
            .collect();
        let exported: Vec<String> = definition.globals().collect();
        let connects = code
            .iter()
            .copied()
            .filter(|global| exported.iter().any(|name| name == global))
            .collect();
        let mut all = code;
        all.extend(
            definition
                .callbacks()
                .filter_map(|name| tables.event(&name)),
        );
        References { all, connects }
    }

    /// A new config's windows: the services their definitions reference start now, before the
    /// windows are made. Those no window references any more stop once the windows are swapped
    /// ([`settle_lifetime`](Self::settle_lifetime)). Its script globals replace the earlier
    /// config's.
    pub(crate) fn load(&self, windows: &[ComponentDefinition]) {
        self.0.referenced.borrow_mut().clear();
        self.0.definitions.borrow_mut().clear();
        self.0.kinds.borrow_mut().clear();
        self.0
            .scripts
            .replace(windows.first(), &self.library_globals());
        self.add_windows(windows);
    }

    /// More windows of the loaded config, the second step of a first load: the services they
    /// reference start too, and none stops.
    pub(crate) fn add(&self, windows: &[ComponentDefinition]) {
        self.0.scripts.add(windows.first(), &self.library_globals());
        self.add_windows(windows);
    }

    /// The globals of the library, which a config's script globals are none of.
    pub(crate) fn library_globals(&self) -> Vec<&'static str> {
        crate::library::RUNTIME_GLOBALS
            .iter()
            .copied()
            .chain([lists::GLOBAL])
            .chain(self.0.registry.tables().globals().map(|(global, _)| global))
            .collect()
    }

    fn add_windows(&self, windows: &[ComponentDefinition]) {
        {
            let mut definitions = self.0.definitions.borrow_mut();
            let mut referenced = self.0.referenced.borrow_mut();
            for window in windows {
                let globals = self.references(window).all;
                referenced.extend(globals.iter().copied());
                definitions.push((window.name().to_owned(), globals));
            }
            info!(referenced = ?*referenced, "referenced globals");
        }
        self.settle_starts();
    }

    /// Notes that the loaded config has a window of `role`, which a service may be needed for.
    pub(crate) fn saw_kind(&self, role: WindowRole) {
        let kind = match role {
            WindowRole::Layer => "LayerWindow",
            WindowRole::Lock => "LockWindow",
            WindowRole::Normal { .. } => "NormalWindow",
            WindowRole::Logic => "Logic",
        };
        if self.0.kinds.borrow_mut().insert(kind) {
            self.settle_starts();
        }
    }

    /// Queues one walk of the `Logic` windows, after a window's frame, unless one is queued or
    /// the config has none.
    pub(crate) fn walk_logic_soon(&self) {
        if self.0.kinds.borrow().contains("Logic") && !self.0.walk_queued.replace(true) {
            self.0.commands.send(Command::Walk);
        }
    }

    /// The queued walk runs now: a frame after this queues another.
    pub(crate) fn walking(&self) {
        self.0.walk_queued.set(false);
    }

    /// Whether the service at `index` is wanted: a global of it referenced or needed.
    fn wanted(&self, index: usize) -> bool {
        let Some(registered) = self.0.registry.get(index) else {
            return false;
        };
        let referenced = self.0.referenced.borrow();
        let kinds = self.0.kinds.borrow();
        registered.definition.globals.iter().any(|global| {
            referenced.contains(global.name)
                || match global.needed {
                    Needed::ByReference => false,
                    Needed::Always => true,
                    Needed::WithKind(kind) => kinds.contains(kind),
                }
        })
    }

    /// Starts every wanted service that isn't running.
    fn settle_starts(&self) {
        for index in 0..self.0.registry.len() {
            if self.wanted(index) {
                self.step(index, Lifecycle::start);
            }
        }
    }

    /// After a load's windows are swapped in: stops the services no window references and the
    /// runtime doesn't need.
    pub(crate) fn settle_lifetime(&self) {
        for index in 0..self.0.registry.len() {
            if !self.wanted(index) {
                self.step(index, Lifecycle::stop);
            }
        }
    }

    /// Moves the service at `index` through its lifecycle, and acts as the step says.
    fn step(&self, index: usize, step: impl FnOnce(&mut Lifecycle) -> Step) {
        let step = {
            let mut entries = self.0.entries.borrow_mut();
            let Some(entry) = entries.get_mut(index) else {
                return;
            };
            step(&mut entry.life)
        };
        match step {
            Step::Start => self.spawn(index),
            Step::Stop => {
                let live = self
                    .0
                    .entries
                    .borrow_mut()
                    .get_mut(index)
                    .and_then(|entry| {
                        entry.sent = None;
                        // a window made before the next run would answer from the run that stops
                        entry.latest = None;
                        entry.shown = None;
                        entry.live.take()
                    });
                if let Some(live) = live {
                    info!(
                        service = self.name(index),
                        "service stopped: no window references it"
                    );
                    live.stop();
                    // and shows that it starts, not that the run that stops is available
                    if let Some(registered) = self.0.registry.get(index) {
                        for global in &registered.definition.globals {
                            self.0.narrowed.borrow_mut().remove(global.name);
                            self.show_availability(global, &Availability::Starting, None);
                        }
                    }
                }
            }
            Step::Wait | Step::Nothing => {}
        }
    }

    fn name(&self, index: usize) -> &'static str {
        self.0
            .registry
            .get(index)
            .map_or("", |registered| registered.definition.service)
    }

    /// Starts a run of the service at `index`, and shows its state where windows have its
    /// globals.
    fn spawn(&self, index: usize) {
        let Some(registered) = self.0.registry.get(index) else {
            return;
        };
        let run = {
            let mut entries = self.0.entries.borrow_mut();
            let Some(entry) = entries.get_mut(index) else {
                return;
            };
            entry.run = entry.run.wrapping_add(1);
            entry.run
        };
        let commands = self.0.commands.clone();
        let tell: Tell = Arc::new(move |update| {
            commands.send(Command::Service {
                service: index,
                run,
                update,
            });
        });
        let Some(spawner) = &self.0.spawner else {
            return;
        };
        let attempts = self
            .0
            .entries
            .borrow()
            .get(index)
            .map(|entry| Arc::clone(&entry.attempts));
        let Some(attempts) = attempts else {
            return;
        };
        match registered.start(spawner, tell, attempts) {
            Ok(live) => {
                info!(service = registered.definition.service, "service started");
                if let Some(entry) = self.0.entries.borrow_mut().get_mut(index) {
                    entry.live = Some(live);
                    entry.sent = None;
                }
                self.apply(index);
                self.recompute(index);
            }
            Err(error) => {
                error!(
                    service = registered.definition.service,
                    error = &error as &dyn std::error::Error,
                    "not starting the service"
                );
                if let Some(entry) = self.0.entries.borrow_mut().get_mut(index) {
                    entry.life.stop();
                    entry.life.stopped();
                }
            }
        }
    }

    /// Handles what the services thread told of run `run` of the service at `service`; what an
    /// earlier run tells once a newer one has started is dropped. An event comes back as a
    /// delivery for the windows, after the latest state is shown.
    pub(crate) fn update(&self, service: usize, run: u64, update: Update) -> Option<Delivery> {
        if self.script(service).is_some() {
            self.0.scripts.update(run, &update);
            return None;
        }
        let current = self
            .0
            .entries
            .borrow()
            .get(service)
            .is_some_and(|entry| entry.run == run);
        if !current {
            return None;
        }
        match update {
            Update::Changed => {
                self.apply(service);
                None
            }
            Update::Event(event) => {
                self.apply(service);
                self.event(service, &*event)
            }
            Update::Stopped => {
                self.step(service, Lifecycle::stopped);
                None
            }
        }
    }

    /// Shows the latest snapshot of the service at `index` in its globals' common properties, and
    /// wakes the bindings whose answer changed.
    fn apply(&self, index: usize) {
        let Some(registered) = self.0.registry.get(index) else {
            return;
        };
        let definition = Rc::clone(&registered.definition);
        let (latest, availability) = {
            let entries = self.0.entries.borrow();
            let Some(live) = entries.get(index).and_then(|entry| entry.live.as_ref()) else {
                return;
            };
            (live.latest(), live.availability())
        };
        let availability_changed = {
            let mut entries = self.0.entries.borrow_mut();
            entries.get_mut(index).is_some_and(|entry| {
                entry.latest = Some(latest.clone());
                let changed = entry.shown.as_ref() != Some(&availability);
                entry.shown = Some(availability.clone());
                changed
            })
        };
        for global in &definition.globals {
            let started = Instant::now();
            self.apply_global(global, &latest, &availability, availability_changed);
            self.0
                .counts
                .borrow_mut()
                .entry(global.name)
                .or_default()
                .applied(started, availability_changed.then_some(&availability));
        }
        self.answers_changed(index, &latest);
    }

    /// Shows `latest` and, when it changed, `availability` in `global`'s common properties.
    fn apply_global(
        &self,
        global: &GlobalDef,
        latest: &Latest,
        availability: &Availability,
        availability_changed: bool,
    ) {
        if !self.0.linked.has(global.name) {
            return;
        }
        let narrowed = narrowed(global, latest, availability);
        let available = *availability == Availability::Available && narrowed.is_none();
        self.show(global, latest, available);
        let narrowed_changed = global.availability.is_some()
            && self
                .0
                .narrowed
                .borrow_mut()
                .insert(global.name, narrowed)
                .flatten()
                != narrowed;
        if availability_changed || narrowed_changed {
            self.show_availability(global, availability, narrowed);
        }
    }

    /// Writes what changed of `global`'s view of `latest` into its common properties, and wakes
    /// the bindings of its functions over the state.
    fn show(&self, global: &GlobalDef, latest: &Latest, available: bool) {
        let state = (available || global.availability.is_none()).then_some(&latest.state);
        let shared = self.shared(global);
        let mut sets = Vec::new();
        {
            let mut shown = self.0.shown.borrow_mut();
            let shown = shown.entry(global.name).or_default();
            global.show_with(state, shown, &shared.contexts, &mut |index, value| {
                sets.push((index, value));
            });
        }
        // outside the borrow: a set reaches into the toolkit
        for (index, value) in sets {
            if let Some(property) = global.properties.get(index) {
                self.0.linked.set(global.name, property, &value);
            }
        }
        let new_state = {
            let mut last = shared.state.borrow_mut();
            let same = match (&*last, state) {
                (Some(last), Some(state)) => Arc::ptr_eq(last, state),
                (None, None) => true,
                _ => false,
            };
            *last = state.cloned();
            !same
        };
        // a publish of answers or an event leaves the state as it was
        if new_state && global.functions.iter().any(|function| function.over_state) {
            let shown = shared.shown.as_ref();
            shown.set(shown.get_untracked().wrapping_add(1));
        }
    }

    /// Wakes the bindings of every window whose query's answer changed in `latest`.
    fn answers_changed(&self, index: usize, latest: &Latest) {
        let uses: Vec<Rc<Use>> = self
            .0
            .entries
            .borrow()
            .get(index)
            .map(|entry| entry.uses.iter().filter_map(Weak::upgrade).collect())
            .unwrap_or_default();
        let available = self
            .0
            .entries
            .borrow()
            .get(index)
            .is_some_and(|entry| entry.shown.as_ref() == Some(&Availability::Available));
        for usage in uses {
            usage.answers_changed(&latest.answers, &latest.failures, available);
        }
    }

    /// The delivery of `event`, which the service at `index` emitted; `None` for an event no
    /// global of it declares.
    fn event(&self, index: usize, event: &dyn Any) -> Option<Delivery> {
        let registered = self.0.registry.get(index)?;
        let (declared, values) = registered.definition.event(event)?;
        let reply_to = declared
            .reply
            .then(|| self.caller(declared.global))
            .flatten();
        Some(Delivery {
            name: declared.callback.clone(),
            arguments: values
                .iter()
                .map(|value| convert::to_slint(value, None))
                .collect(),
            reply_to,
            input: declared.input,
        })
    }

    /// The output that has the focus, from the first running, available service whose view says
    /// ([`Project::focused_output`](atria_core::definition::Project::focused_output)).
    pub(crate) fn focused_output(&self) -> Option<String> {
        let entries = self.0.entries.borrow();
        entries.iter().enumerate().find_map(|(index, entry)| {
            if entry.live.is_none() || entry.shown != Some(Availability::Available) {
                return None;
            }
            let state = &*entry.latest.as_ref()?.state;
            let registered = self.0.registry.get(index)?;
            registered
                .definition
                .globals
                .iter()
                .find_map(|global| global.focused_output(state))
        })
    }

    /// The window that last called an action of `global`; it may be gone since.
    pub(crate) fn caller(&self, global: &str) -> Option<WindowId> {
        self.0.callers.borrow().get(global).copied()
    }

    /// The place of the script global at service index `service`, past the registry's.
    fn script(&self, service: usize) -> Option<usize> {
        service.checked_sub(self.0.registry.len())
    }

    /// Holds the joined demand as the services last heard it, while a reload swaps its windows,
    /// and returns the freeze's number for its [`thaw`](Self::thaw). An action sent meanwhile
    /// finds the demand of the windows before the swap.
    pub(crate) fn freeze(&self) -> u64 {
        self.0.frozen.set(true);
        self.0.scripts.freeze();
        let freeze = self.0.freezes.get().wrapping_add(1);
        self.0.freezes.set(freeze);
        freeze
    }

    /// Ends the hold of the latest freeze, `freeze`, and sends each service the demand of the
    /// windows there now, where it changed; the thaw of an earlier freeze ends nothing.
    pub(crate) fn thaw(&self, freeze: u64) {
        if freeze != self.0.freezes.get() {
            debug!("an earlier reload's windows drew: the demand stays held for the latest");
            return;
        }
        self.0.frozen.set(false);
        for index in 0..self.0.registry.len() {
            self.recompute(index);
        }
        self.0.scripts.thaw();
    }

    /// Joins the counting windows' uses of the service at `index` into its demand, and sends it
    /// when it changed. Nothing while frozen: the thaw sends it. Returns whether the service has
    /// something to deliver for it: its demand changed, or a script's program started.
    pub(crate) fn recompute(&self, index: usize) -> bool {
        if let Some(script) = self.script(index) {
            return self.0.scripts.recompute(script);
        }
        if self.0.frozen.get() {
            return false;
        }
        let Some(registered) = self.0.registry.get(index) else {
            return false;
        };
        let mut demanded = Demanded::default();
        {
            let mut entries = self.0.entries.borrow_mut();
            let Some(entry) = entries.get_mut(index) else {
                return false;
            };
            if entry.live.is_none() {
                return false;
            }
            entry.uses.retain(|usage| usage.strong_count() > 0);
            for usage in entry.uses.iter().filter_map(Weak::upgrade) {
                usage.add_to(&mut demanded);
            }
        }
        let demand = registered.definition.demand(&demanded, &mut |error| {
            warn!(
                service = registered.definition.service,
                error = &error as &dyn std::error::Error,
                "a call the definition refuses"
            );
        });
        let watched = registered.definition.watched(&demanded);
        let dropped = {
            let mut entries = self.0.entries.borrow_mut();
            entries
                .get_mut(index)
                .filter(|entry| entry.watched != watched)
                .map(|entry| {
                    entry.watched.clone_from(&watched);
                    entry.attempts.set_watched(&watched)
                })
        };
        // what stopped being watched reads idle now
        for key in dropped.iter().flatten() {
            self.wake_attempt(index, key);
        }
        let mut entries = self.0.entries.borrow_mut();
        let Some(entry) = entries.get_mut(index) else {
            return false;
        };
        if entry.sent.as_ref() == Some(&demand) {
            return false;
        }
        let Some(live) = &entry.live else {
            return false;
        };
        debug!(service = registered.definition.service, ?demand, "demand");
        if tracing::enabled!(target: "atria_test", tracing::Level::INFO) {
            let name = |property| self.property_name(property);
            let reads: Vec<String> = entry
                .uses
                .iter()
                .filter_map(Weak::upgrade)
                .flat_map(|usage| usage.demand(&name))
                .collect();
            tracing::info!(
                target: "atria_test",
                event = "demand_changed",
                service = registered.definition.service,
                reads = reads.join(","),
            );
        }
        live.demand(demand.clone());
        entry.sent = Some(demand);
        entry.changes = entry.changes.saturating_add(1);
        true
    }

    /// What the service at `index` says when it has delivered what its demand asks for, with its
    /// name; `None` when there is nothing to wait for.
    fn delivery(&self, index: usize) -> Option<(&'static str, live::Wait)> {
        if let Some(script) = self.script(index) {
            return self.0.scripts.delivered(script);
        }
        let entries = self.0.entries.borrow();
        let live = entries.get(index)?.live.as_ref()?;
        Some((self.name(index), live.settled()))
    }

    /// Recomputes the demand of every service among `services`, each once.
    pub(crate) fn recompute_all(&self, services: impl IntoIterator<Item = usize>) {
        let mut seen = BTreeSet::new();
        for service in services {
            if seen.insert(service) {
                self.recompute(service);
            }
        }
    }

    /// Sends the internal action `action` of `global`'s service, its arguments `arguments` as text
    /// converted to the declared types: for IPC, which reaches actions no window's callback
    /// sends. An event that answers it goes to no window in particular.
    ///
    /// # Errors
    ///
    /// When no service has the global or the action (with the nearest names as hints), the service
    /// isn't running, or the arguments don't parse.
    pub(crate) fn send_internal(
        &self,
        global: &str,
        action: &str,
        arguments: &[String],
    ) -> Result<(), ipc::Refusal> {
        let not_found = |what: String, known: &[&str], name: &str| {
            let mut refusal = ipc::Refusal::new(ipc::ErrorCode::NotFound, what);
            if let Some(nearest) = nearest(name, known) {
                refusal = refusal.hint(format!("did you mean `{nearest}`?"));
            }
            refusal
        };
        let unknown_global = || {
            let tables = self.0.registry.tables();
            let known: Vec<&str> = tables.globals().map(|(known, _)| known).collect();
            not_found(
                format!("no service has the global `{global}`"),
                &known,
                global,
            )
        };
        let index = self
            .0
            .registry
            .service_of(global)
            .ok_or_else(unknown_global)?;
        let registered = self.0.registry.get(index).ok_or_else(unknown_global)?;
        let definition = registered
            .definition
            .internal_action(action)
            .ok_or_else(|| {
                let known: Vec<&str> = registered
                    .definition
                    .internal
                    .iter()
                    .map(|known| known.name)
                    .collect();
                not_found(
                    format!("`{global}` has no internal action `{action}`"),
                    &known,
                    action,
                )
            })?;
        let values: Vec<Value> = arguments
            .iter()
            .enumerate()
            .map(|(place, text)| {
                let ty = definition
                    .arguments
                    .get(place)
                    .map_or("string", |argument| argument.slint_type.as_ref());
                text_value(ty, text)
            })
            .collect();
        let parsed = definition
            .parse(&values, None)
            .map_err(|error| ipc::Refusal::new(ipc::ErrorCode::BadArguments, error.to_string()))?;
        let entries = self.0.entries.borrow();
        let live = entries
            .get(index)
            .and_then(|entry| entry.live.as_ref())
            .ok_or_else(|| {
                ipc::Refusal::new(
                    ipc::ErrorCode::Refused,
                    format!("`{global}`'s service doesn't run"),
                )
            })?;
        live.send(parsed);
        self.0.callers.borrow_mut().remove(global);
        Ok(())
    }

    /// Links a new window's copies of the globals `connects` names (its definition's
    /// references that the root exports) to their common properties, implements their callbacks
    /// in it, and makes its uses of them, which the window keeps; the first window of a global
    /// fills its common properties.
    pub(crate) fn connect(
        &self,
        instance: &ComponentInstance,
        connects: &BTreeSet<&'static str>,
    ) -> Vec<Rc<Use>> {
        let registry = Rc::clone(&self.0.registry);
        let mut uses = Vec::new();
        for &global_name in connects {
            let Some(index) = registry.service_of(global_name) else {
                continue;
            };
            let Some(registered) = registry.get(index) else {
                continue;
            };
            let Some(global) = registered
                .definition
                .globals
                .iter()
                .find(|global| global.name == global_name)
            else {
                continue;
            };
            if self.0.linked.attach(global.name, instance) {
                self.0.shown.borrow_mut().remove(global.name);
                let latest = self.0.entries.borrow().get(index).and_then(|entry| {
                    Some((
                        entry.live.as_ref()?.latest(),
                        entry.live.as_ref()?.availability(),
                    ))
                });
                if let Some((latest, availability)) = latest {
                    let narrowed = narrowed(global, &latest, &availability);
                    if global.availability.is_some() {
                        self.0.narrowed.borrow_mut().insert(global.name, narrowed);
                    }
                    let available = availability == Availability::Available && narrowed.is_none();
                    self.show(global, &latest, available);
                    self.show_availability(global, &availability, narrowed);
                } else {
                    self.show(global, &idle(), false);
                }
            }
            let reads = global
                .properties
                .iter()
                .enumerate()
                .filter_map(|(at, property)| {
                    let read = property.read?;
                    Some(Read {
                        handle: instance.global_property_handle(global.name, property.name)?,
                        property: read.property,
                        presence: read.property.index != at,
                    })
                })
                .collect();
            let usage = Rc::new(Use::new(index, global.name, reads));
            if let Some(entry) = self.0.entries.borrow_mut().get_mut(index) {
                entry.uses.push(Rc::downgrade(&usage));
            }
            uses.push(usage);
        }
        for usage in &uses {
            self.connect_callbacks(instance, usage, &uses);
        }
        self.0.scripts.connect(instance, &mut uses);
        uses
    }

    /// Writes `availability` into `global`'s properties for it, or `narrowed` where its view says
    /// it can't work though its service runs.
    fn show_availability(
        &self,
        global: &GlobalDef,
        availability: &Availability,
        narrowed: Option<UnavailableReason>,
    ) {
        let Some((available_at, reason_at)) = global.availability_properties() else {
            return;
        };
        if let Some(property) = global.properties.get(available_at) {
            let available = *availability == Availability::Available && narrowed.is_none();
            self.0
                .linked
                .set(global.name, property, &Value::Bool(available));
        }
        if let Some(property) = global.properties.get(reason_at) {
            self.0.linked.set(
                global.name,
                property,
                &availability_value(narrowed.or_else(|| availability.reason())),
            );
        }
    }

    /// Implements `usage`'s global's callbacks in `instance`. `uses` are the window's uses, of
    /// which an action first settles those of its own service.
    fn connect_callbacks(&self, instance: &ComponentInstance, usage: &Rc<Use>, uses: &[Rc<Use>]) {
        let Some(registered) = self.0.registry.get(usage.service) else {
            return;
        };
        let definition = Rc::clone(&registered.definition);
        let Some((global_at, global)) = definition
            .globals
            .iter()
            .enumerate()
            .find(|(_, global)| global.name == usage.global)
        else {
            return;
        };
        let names: Vec<String> = instance
            .definition()
            .global_callbacks(global.name)
            .map(Iterator::collect)
            .unwrap_or_default();
        let own: Rc<[Rc<Use>]> = uses
            .iter()
            .filter(|other| other.service == usage.service)
            .cloned()
            .collect();
        for name in names {
            let Some(callable) = global.callable(&name) else {
                continue;
            };
            let handler = self.handler(instance, &definition, global_at, callable, usage, &own);
            if let Err(error) = instance.set_global_callback(global.name, &name, handler) {
                // the library and the runtime disagree
                error!(
                    global = global.name,
                    callback = name,
                    error = &error as &dyn std::error::Error,
                    "connecting a library global"
                );
            }
        }
    }

    /// The handler of one of a global's callbacks in a window.
    fn handler(
        &self,
        instance: &ComponentInstance,
        definition: &Rc<Definition>,
        global_at: usize,
        callable: Callable<'_>,
        usage: &Rc<Use>,
        own: &Rc<[Rc<Use>]>,
    ) -> Answerer {
        let global = global_of(definition, global_at);
        match callable {
            Callable::Action(action) => {
                let at = global.and_then(|global| {
                    global
                        .actions
                        .iter()
                        .position(|known| known.name == action.name)
                });
                self.action_handler(instance, definition, global_at, at, own)
            }
            Callable::Rate(rate) => {
                let common = global.and_then(|global| {
                    let property = global.properties.get(rate.property.index)?;
                    self.0.linked.common(global.name, property.name)
                });
                rate_handler(rate.name, common, usage)
            }
            Callable::Function(function) => {
                let at = global.and_then(|global| {
                    global
                        .functions
                        .iter()
                        .position(|known| known.name == function.name)
                });
                let shared = global.map(|global| self.shared(global));
                function_handler(instance, definition, global_at, at, shared, usage)
            }
            Callable::Query(query) => {
                let at = global.and_then(|global| {
                    global
                        .queries
                        .iter()
                        .position(|known| known.name == query.name)
                });
                self.query_handler(instance, definition, global_at, at, query.name, usage)
            }
            Callable::FunctionAttempt(function) => {
                let at = global.and_then(|global| {
                    global
                        .functions
                        .iter()
                        .position(|known| known.name == function.name)
                });
                let shared = global.map(|global| self.shared(global));
                function_attempt_handler(instance, definition, global_at, at, shared, usage)
            }
            Callable::ActionAttempt(action) => {
                self.action_attempt_handler(definition, global_at, action, usage)
            }
            Callable::QueryAttempt(query) => {
                let at = global.and_then(|global| {
                    global
                        .queries
                        .iter()
                        .position(|known| known.name == query.name)
                });
                self.query_attempt_handler(instance, definition, global_at, at, usage)
            }
            Callable::Activity(activity) => {
                let name = activity.callback;
                let usage = Rc::downgrade(usage);
                Box::new(move |args| {
                    if let (Some(values), Some(usage)) = (convert::arguments(args), usage.upgrade())
                    {
                        usage.touch(name, &values);
                    }
                    slint_interpreter::Value::Bool(true)
                })
            }
        }
    }

    /// An action's handler: it sends the action at `at` of the global at `global_at`.
    fn action_handler(
        &self,
        instance: &ComponentInstance,
        definition: &Rc<Definition>,
        global_at: usize,
        at: Option<usize>,
        own: &Rc<[Rc<Use>]>,
    ) -> Answerer {
        let Some(at) = at else {
            return Box::new(|_| slint_interpreter::Value::Void);
        };
        let weak = Rc::downgrade(&self.0);
        let definition = Rc::clone(definition);
        let own = Rc::clone(own);
        let window = instance.as_weak();
        let id = WindowId::of(instance.window());
        let globals = Globals::default();
        Box::new(move |args| {
            let (Some(inner), Some(mut values)) = (weak.upgrade(), convert::arguments(args)) else {
                return slint_interpreter::Value::Void;
            };
            let services = Services(inner);
            if let Some(action) = global_of(&definition, global_at).and_then(|g| g.actions.get(at))
                && action.window_point
                && let Some(instance) = window.upgrade()
            {
                into_layout(action, &mut values, layout_origin(&instance, &globals));
            }
            services.act(
                &Called {
                    definition: &definition,
                    global_at,
                    at,
                    own: &own,
                    id,
                    window: &window,
                },
                &values,
            );
            convert::wipe(&mut values);
            slint_interpreter::Value::Void
        })
    }

    /// An action's attempt: what the service's table holds of the call on the target the
    /// arguments name, and the binding depends on the probe that wakes when it changes.
    fn action_attempt_handler(
        &self,
        definition: &Rc<Definition>,
        global_at: usize,
        action: &ActionDef,
        usage: &Rc<Use>,
    ) -> Answerer {
        let weak = Rc::downgrade(&self.0);
        let usage = Rc::downgrade(usage);
        let definition = Rc::clone(definition);
        let (name, callback, service) = (
            action.name,
            action.attempt.map_or("", |attempt| attempt.callback),
            usage.upgrade().map(|usage| usage.service),
        );
        Box::new(move |args| {
            let (Some(inner), Some(usage), Some(mut values), Some(service)) = (
                weak.upgrade(),
                usage.upgrade(),
                convert::arguments(args),
                service,
            ) else {
                return slint_interpreter::Value::Void;
            };
            let Some(global) = global_of(&definition, global_at) else {
                return slint_interpreter::Value::Void;
            };
            // the binding depends on the attempt's probe, which a call or an end wakes
            usage.touch(callback, &values);
            let key = AttemptKey::new(global.name, name, values.iter().map(TargetValue::of));
            convert::wipe(&mut values);
            let attempt = inner
                .entries
                .borrow()
                .get(service)
                .map_or(AttemptValue::IDLE, |entry| entry.attempts.read(&key));
            global
                .attempts
                .as_ref()
                .map_or(slint_interpreter::Value::Void, |attempts| {
                    convert::to_slint(&attempts.value(&attempt), None)
                })
        })
    }

    /// A query's attempt: whether the query is answered, from the service's latest snapshot.
    fn query_attempt_handler(
        &self,
        instance: &ComponentInstance,
        definition: &Rc<Definition>,
        global_at: usize,
        at: Option<usize>,
        usage: &Rc<Use>,
    ) -> Answerer {
        let Some(at) = at else {
            return Box::new(|_| slint_interpreter::Value::Void);
        };
        let weak = Rc::downgrade(&self.0);
        let service = usage.service;
        let usage = Rc::downgrade(usage);
        let definition = Rc::clone(definition);
        let window = instance.as_weak();
        Box::new(move |args| {
            let (Some(inner), Some(usage), Some(mut values)) =
                (weak.upgrade(), usage.upgrade(), convert::arguments(args))
            else {
                return slint_interpreter::Value::Void;
            };
            let Some(global) = global_of(&definition, global_at) else {
                return slint_interpreter::Value::Void;
            };
            let Some((query, callback)) = global
                .queries
                .get(at)
                .and_then(|query| Some((query, query.attempt?)))
            else {
                return slint_interpreter::Value::Void;
            };
            let (latest, available) = {
                let entries = inner.entries.borrow();
                let entry = entries.get(service);
                (
                    entry.and_then(|entry| entry.latest.clone()),
                    entry.is_some_and(|entry| {
                        entry.shown.as_ref() == Some(&Availability::Available)
                    }),
                )
            };
            let latest = latest.unwrap_or_else(idle);
            let scale = window_scale(&window);
            let attempt = usage.attempt_of_query(
                callback,
                &values,
                scale,
                || query.parse(&values, scale).ok(),
                (&latest.answers, &latest.failures, available),
            );
            convert::wipe(&mut values);
            global
                .attempts
                .as_ref()
                .map_or(slint_interpreter::Value::Void, |attempts| {
                    convert::to_slint(&attempts.value(&attempt), None)
                })
        })
    }

    /// A query's handler: it answers from the service's latest snapshot, and makes the calling
    /// binding depend on its probe.
    fn query_handler(
        &self,
        instance: &ComponentInstance,
        definition: &Rc<Definition>,
        global_at: usize,
        at: Option<usize>,
        name: &'static str,
        usage: &Rc<Use>,
    ) -> Answerer {
        let Some(at) = at else {
            return Box::new(|_| slint_interpreter::Value::Void);
        };
        let weak = Rc::downgrade(&self.0);
        let service = usage.service;
        let usage = Rc::downgrade(usage);
        let definition = Rc::clone(definition);
        let window = instance.as_weak();
        Box::new(move |args| {
            let (Some(inner), Some(usage), Some(mut values)) =
                (weak.upgrade(), usage.upgrade(), convert::arguments(args))
            else {
                return slint_interpreter::Value::Void;
            };
            let Some(query) =
                global_of(&definition, global_at).and_then(|global| global.queries.get(at))
            else {
                return slint_interpreter::Value::Void;
            };
            let latest = inner
                .entries
                .borrow()
                .get(service)
                .and_then(|entry| entry.latest.clone());
            let scale = window_scale(&window);
            let (answer, shown, model) = usage.ask(
                name,
                &values,
                scale,
                || query.parse(&values, scale).ok(),
                latest.as_ref().map(|latest| &*latest.answers),
            );
            convert::wipe(&mut values);
            let value = match shown {
                Some(value) => value,
                None => Rc::new(
                    answer.map_or_else(|| query.pending_value(), |answer| answer.to_value()),
                ),
            };
            match (&*value, model) {
                (Value::List(items), Some(model)) => {
                    let rows: Vec<_> = items
                        .iter()
                        .map(|item| convert::to_slint(item, None))
                        .collect();
                    convert::replacing_rows_into(&model, &rows)
                }
                _ => convert::to_slint(&value, None),
            }
        })
    }

    /// What `global`'s view and functions share, made once.
    fn shared(&self, global: &GlobalDef) -> Rc<Shared> {
        Rc::clone(
            self.0
                .shared
                .borrow_mut()
                .entry(global.name)
                .or_insert_with(|| {
                    Rc::new(Shared {
                        contexts: global.contexts(),
                        shown: Rc::pin(Property::new(0)),
                        state: RefCell::new(None),
                    })
                }),
        )
    }

    /// Sends the action a window called with `values`: the window's uses of the service settle
    /// first, so the action finds the work its window's bindings call for; an action that
    /// activates waits for its token, and the service's actions sent after it wait with it.
    fn act(&self, called: &Called<'_>, values: &[Value]) {
        let Some(global) = global_of(called.definition, called.global_at) else {
            return;
        };
        let Some(action) = global.actions.get(called.at) else {
            return;
        };
        self.0.callers.borrow_mut().insert(global.name, called.id);
        let mut changed = false;
        for usage in called.own {
            changed |= usage.settle();
        }
        let Some(service) = called
            .own
            .first()
            .map(|usage| usage.service)
            .or_else(|| self.0.registry.service_of(global.name))
        else {
            return;
        };
        if changed {
            self.recompute(service);
        }
        // the window counts what the action waits for, though it hides at once, until its
        // service has done it
        let hold = self.hold(called.own, Held::Keep);
        let sent = Sent {
            global_at: called.global_at,
            at: called.at,
            service,
        };
        let waits = self.0.activating.borrow().contains_key(&service);
        if !(waits || action.activates) {
            self.send(called.definition, &sent, values, None, hold);
            return;
        }
        let queued = Queued {
            definition: Rc::clone(called.definition),
            sent,
            values: values.to_vec(),
            activates: action.activates.then(|| called.window.clone()),
            hold: Cell::new(Some(hold)),
        };
        {
            let mut activating = self.0.activating.borrow_mut();
            if let Some(waiting) = activating.get_mut(&service) {
                waiting.push_back(queued);
                return;
            }
            activating.insert(service, VecDeque::new());
        }
        if let Some(queued) = self.ask_token(queued) {
            self.activated(&queued, None);
        }
    }

    /// Asks for the token of `queued`, an action that activates, which is sent once it comes;
    /// `queued` back when no token can be asked for, its window gone or no compositor to ask.
    fn ask_token(&self, queued: Queued) -> Option<Queued> {
        let activation = self.0.activation.borrow().clone();
        let instance = queued.activates.as_ref().and_then(slint::Weak::upgrade);
        let (Some(activation), Some(instance)) = (activation, instance) else {
            return Some(queued);
        };
        let mut token = Token {
            services: Rc::downgrade(&self.0),
            queued: Some(queued),
        };
        activation.request(
            instance.window(),
            Box::new(move |answer| token.done(answer)),
        );
        None
    }

    /// Sends `queued`, whose token came, then the actions of its service that waited behind
    /// it, until one waits for a token of its own.
    fn activated(&self, queued: &Queued, token: Option<String>) {
        let service = queued.sent.service;
        self.send_queued(queued, token);
        loop {
            let next = {
                let mut activating = self.0.activating.borrow_mut();
                let Some(waiting) = activating.get_mut(&service) else {
                    return;
                };
                let Some(next) = waiting.pop_front() else {
                    activating.remove(&service);
                    return;
                };
                next
            };
            if next.activates.is_none() {
                self.send_queued(&next, None);
                continue;
            }
            match self.ask_token(next) {
                Some(next) => self.send_queued(&next, None),
                None => return,
            }
        }
    }

    fn send_queued(&self, queued: &Queued, token: Option<String>) {
        if let Some(hold) = queued.hold.take() {
            self.send(
                &queued.definition,
                &queued.sent,
                &queued.values,
                token,
                hold,
            );
        }
    }

    /// Parses and sends an action of a global's callback, and keeps `hold`, the sending window's
    /// uses, counting until the service is quiet.
    fn send(
        &self,
        definition: &Definition,
        sent: &Sent,
        values: &[Value],
        token: Option<String>,
        hold: Hold,
    ) {
        let Some((global, action)) = global_of(definition, sent.global_at)
            .and_then(|global| Some((global.name, global.actions.get(sent.at)?)))
        else {
            self.release(hold);
            return;
        };
        let begun = self.begin_attempt(sent.service, global, action, values);
        if matches!(begun, Some((_, Began::Joined))) {
            // the same wanted value is in flight: its attempt is this call's too
            self.release(hold);
            return;
        }
        let parsed = match action.parse(values, token) {
            Ok(parsed) => parsed,
            Err(error) => {
                warn!(
                    action = action.name,
                    error = &error as &dyn std::error::Error,
                    "an action the definition refuses"
                );
                if let Some((key, Began::Started(call) | Began::Replaced(call))) = &begun {
                    self.refuse_attempt(sent.service, key, call, Why::Invalid, &error.to_string());
                }
                self.release(hold);
                return;
            }
        };
        let parsed = match &begun {
            Some((_, Began::Started(call) | Began::Replaced(call))) => {
                parsed.with_call(call.clone())
            }
            _ => parsed,
        };
        // asked once the action is sent: the service's quiet comes after it
        let quiet = {
            let entries = self.0.entries.borrow();
            entries
                .get(sent.service)
                .and_then(|entry| entry.live.as_ref())
                .map(|live| {
                    live.send(parsed);
                    live.quiet()
                })
        };
        if let Some(quiet) = quiet {
            self.release_when_quiet(hold, sent.service, quiet);
        } else {
            debug!(action = action.name, "the service doesn't run, dropped");
            if let Some((key, Began::Started(call) | Began::Replaced(call))) = &begun {
                self.refuse_attempt(
                    sent.service,
                    key,
                    call,
                    Why::Unavailable,
                    "the service isn't running",
                );
            }
            self.release(hold);
        }
    }

    /// Begins the attempt of `action` called with `values`, when it has one or feeds another's:
    /// its key, and what became of the call; `None` for an action without. A call that doesn't
    /// join one in flight arms the wait timer ([`arm_wait`](Self::arm_wait)).
    fn begin_attempt(
        &self,
        service: usize,
        global: &'static str,
        action: &ActionDef,
        values: &[Value],
    ) -> Option<(AttemptKey, Began)> {
        // an action that reports through another's attempt begins that one
        let (name, target) = match (action.attempt, action.feeds) {
            (Some(decl), _) => (action.name, decl.target),
            (None, Some(feed)) => (feed.action, feed.target),
            (None, None) => return None,
        };
        let key = AttemptKey::of(global, name, values, target);
        let (attempts, available) = {
            let entries = self.0.entries.borrow();
            let entry = entries.get(service)?;
            (
                Arc::clone(&entry.attempts),
                entry.shown.as_ref() == Some(&Availability::Available),
            )
        };
        let repeat = matches!(action.kind, ActionKind::Command { repeat: true });
        let wanted = attempts.wanted(values, target);
        let began = attempts.begin(&key, wanted, repeat, available);
        if !matches!(began, Began::Joined) {
            self.wake_attempt(service, &key);
            self.arm_wait(service);
        }
        Some((key, began))
    }

    /// Ends a call that never reached the service.
    fn refuse_attempt(
        &self,
        service: usize,
        key: &AttemptKey,
        call: &Call,
        shared: Why,
        detail: &str,
    ) {
        let attempts = self
            .0
            .entries
            .borrow()
            .get(service)
            .map(|entry| Arc::clone(&entry.attempts));
        if let Some(attempts) = attempts {
            attempts.refuse(call, shared, detail);
            self.wake_attempt(service, key);
        }
    }

    /// Wakes the bindings of every window that read the attempt `key` of the service.
    fn wake_attempt(&self, service: usize, key: &AttemptKey) {
        let Some(callback) = self.0.registry.get(service).and_then(|registered| {
            registered
                .definition
                .globals
                .iter()
                .filter(|global| global.name == key.global())
                .flat_map(|global| &global.actions)
                .find(|action| action.name == key.callback())
                .and_then(|action| action.attempt)
                .map(|attempt| attempt.callback)
        }) else {
            return;
        };
        let uses: Vec<Rc<Use>> = self
            .0
            .entries
            .borrow()
            .get(service)
            .map(|entry| entry.uses.iter().filter_map(Weak::upgrade).collect())
            .unwrap_or_default();
        for usage in uses {
            usage.wake_attempt(callback, key);
        }
    }

    /// Sets the timer that ends the calls waiting for the service past its bound to the first one
    /// that does, or stops it when none waits.
    fn arm_wait(&self, service: usize) {
        let entries = self.0.entries.borrow();
        let Some(entry) = entries.get(service) else {
            return;
        };
        let Some(at) = entry.attempts.next_waiting() else {
            entry.wait_timer.stop();
            return;
        };
        let bound = at.saturating_duration_since(tokio::time::Instant::now());
        let commands = self.0.commands.clone();
        entry.wait_timer.start(
            slint::TimerMode::SingleShot,
            bound.max(Duration::from_millis(1)),
            move || commands.send(Command::Attempts(service)),
        );
    }

    /// A watched attempt of `service` changed on the services thread, or a call waited its bound:
    /// shows the latest state first, so an attempt never shows `done` before the state it caused,
    /// then wakes the bindings that read what changed.
    pub(crate) fn attempts_changed(&self, service: usize) {
        self.apply(service);
        let Some(attempts) = self
            .0
            .entries
            .borrow()
            .get(service)
            .map(|entry| Arc::clone(&entry.attempts))
        else {
            return;
        };
        let mut keys = attempts.expire_waiting();
        keys.extend(attempts.take_dirty());
        for key in &keys {
            self.wake_attempt(service, key);
        }
        self.arm_wait(service);
    }

    /// Each global as `msg status` shows it: the globals of the services that run or are wanted, in
    /// registration order, then the config's script globals.
    pub(crate) fn status(&self) -> Vec<ipc::Service> {
        let now = Instant::now();
        let ago = |at: Option<Instant>| {
            at.map(|at| {
                u64::try_from(now.saturating_duration_since(at).as_millis()).unwrap_or(u64::MAX)
            })
        };
        let entries = self.0.entries.borrow();
        let counts = self.0.counts.borrow();
        let mut services = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let wanted = self.wanted(index);
            let running = entry.live.is_some();
            if !(running || wanted) {
                continue;
            }
            let Some(registered) = self.0.registry.get(index) else {
                continue;
            };
            for global in &registered.definition.globals {
                let counts = counts.get(global.name).cloned().unwrap_or_default();
                let shown = entry
                    .shown
                    .as_ref()
                    .filter(|_| running && global.availability.is_some());
                let narrowed = shown
                    .zip(entry.latest.as_ref())
                    .and_then(|(shown, latest)| narrowed(global, latest, shown));
                let reason = narrowed
                    .or_else(|| shown.and_then(Availability::reason))
                    .map_or("", UnavailableReason::as_str);
                services.push(ipc::Service {
                    global: global.name.to_owned(),
                    available: shown.map(|availability| {
                        *availability == Availability::Available && narrowed.is_none()
                    }),
                    unavailable_reason: reason.to_owned(),
                    waiting_for: waiting_for(reason).to_owned(),
                    snapshots: counts.updates,
                    last_snapshot_ms_ago: ago(counts.last),
                    apply_us: counts.apply_ns / 1000,
                    apply_max_us: counts.apply_max_ns / 1000,
                    running,
                    wanted,
                    since_ms_ago: ago(counts.since),
                    restarts: counts.restarts,
                    last_error: counts.last_error,
                    ..ipc::Service::default()
                });
            }
        }
        services.extend(self.0.scripts.status());
        services
    }

    /// What the globals' contexts keep for reuse, by name, for `msg stats`.
    pub(crate) fn caches(&self) -> Vec<ipc::Cache> {
        let mut caches: Vec<ipc::Cache> = self
            .0
            .shared
            .borrow()
            .values()
            .flat_map(|shared| shared.contexts.cache_stats())
            .map(|cache| ipc::Cache {
                name: cache.name.to_owned(),
                entries: cache.entries,
                bytes: cache.bytes,
            })
            .collect();
        caches.sort_by(|a, b| a.name.cmp(&b.name));
        caches
    }

    /// The service behind `global`, as the logs name it.
    pub(crate) fn service_of(&self, global: &str) -> Option<&'static str> {
        self.0.registry.tables().service(global)
    }

    /// Why the service behind `global` runs or doesn't, and what `windows`, each with its label,
    /// do with the global, for `msg why`.
    ///
    /// # Errors
    ///
    /// When no service has the global, with the nearest names as hints.
    pub(crate) fn why(
        &self,
        global: &str,
        windows: &[(String, &[Rc<Use>])],
    ) -> Result<ipc::Why, ipc::Refusal> {
        let tables = self.0.registry.tables();
        let Some((index, registered, definition)) =
            self.0.registry.service_of(global).and_then(|index| {
                let registered = self.0.registry.get(index)?;
                let definition = registered
                    .definition
                    .globals
                    .iter()
                    .find(|known| known.name == global)?;
                Some((index, registered, definition))
            })
        else {
            let known: Vec<&str> = tables.globals().map(|(known, _)| known).collect();
            let mut refusal = ipc::Refusal::new(
                ipc::ErrorCode::NotFound,
                format!("no service has the global `{global}`"),
            );
            if let Some(nearest) = nearest(global, &known) {
                refusal = refusal.hint(format!("did you mean `{nearest}`?"));
            }
            return Err(refusal);
        };
        let service = registered.definition.service;
        let running = self
            .0
            .entries
            .borrow()
            .get(index)
            .is_some_and(|entry| entry.live.is_some());
        let mut referenced_by: Vec<String> = self
            .0
            .definitions
            .borrow()
            .iter()
            .filter(|(_, references)| references.contains(definition.name))
            .map(|(name, _)| name.clone())
            .collect();
        referenced_by.sort();
        let reason = self.why_reason(index, running, !referenced_by.is_empty());
        let windows = windows
            .iter()
            .filter_map(|(label, uses)| {
                let usage = uses.iter().find(|usage| usage.global == definition.name)?;
                let row = why_window(label, definition, usage);
                (!(row.reads.is_empty() && row.asks.is_empty() && row.places.is_empty()))
                    .then_some(row)
            })
            .collect();
        let work = atria_core::service_metrics()
            .into_iter()
            .filter(|metrics| running && metrics.name == service)
            .flat_map(|metrics| metrics.work)
            .map(|work| ipc::WorkItem {
                item: work.item,
                state: work.state,
            })
            .collect();
        Ok(ipc::Why {
            global: definition.name.to_owned(),
            service: service.to_owned(),
            running,
            reason,
            referenced_by,
            windows,
            work,
        })
    }

    /// Why the service at `index` runs or doesn't, in words.
    fn why_reason(&self, index: usize, running: bool, referenced: bool) -> String {
        let needed: Vec<String> = self
            .0
            .registry
            .get(index)
            .map(|registered| {
                let kinds = self.0.kinds.borrow();
                registered
                    .definition
                    .globals
                    .iter()
                    .filter_map(|global| match global.needed {
                        Needed::ByReference => None,
                        Needed::Always => Some("the runtime always needs it".to_owned()),
                        Needed::WithKind(kind) => kinds
                            .contains(kind)
                            .then(|| format!("the config has a `{kind}`")),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let wanted = referenced || !needed.is_empty();
        let mut because: Vec<String> = Vec::new();
        if referenced {
            because.push("a loaded window references it".to_owned());
        }
        because.extend(needed);
        match (running, wanted) {
            (true, true) => format!("runs: {}", because.join(", ")),
            (true, false) => "stops: no loaded window references it".to_owned(),
            (false, true) => format!(
                "doesn't run though {}: it failed to start, see the log",
                because.join(", ")
            ),
            (false, false) => "doesn't run: no loaded window references it".to_owned(),
        }
    }

    /// The name of the property `property`, for `msg stats`.
    pub(crate) fn property_name(&self, property: PropertyId) -> &'static str {
        self.0
            .registry
            .service_of(property.global)
            .and_then(|index| self.0.registry.get(index))
            .and_then(|registered| {
                registered
                    .definition
                    .globals
                    .iter()
                    .find(|global| global.name == property.global)?
                    .properties
                    .get(property.index)
                    .map(|property| property.name)
            })
            .or_else(|| self.0.scripts.property_name(property))
            .unwrap_or("")
    }

    /// The handler names of every service's events, which windows take and IPC doesn't call.
    pub(crate) fn event_names(&self) -> BTreeSet<String> {
        self.0
            .registry
            .definitions()
            .flat_map(|definition| &definition.globals)
            .flat_map(|global| &global.events)
            .map(|event| event.callback.clone())
            .collect()
    }

    /// Whether the service called `name` runs.
    #[cfg(test)]
    pub(crate) fn running(&self, name: &str) -> bool {
        self.0.registry.index(name).is_some_and(|index| {
            self.0
                .entries
                .borrow()
                .get(index)
                .is_some_and(|entry| entry.live.is_some())
        })
    }

    /// Whether the service called `name` has stopped, its last stop ended.
    #[cfg(test)]
    pub(crate) fn stopped(&self, name: &str) -> bool {
        self.0.registry.index(name).is_some_and(|index| {
            self.0
                .entries
                .borrow()
                .get(index)
                .is_some_and(|entry| entry.life.phase() == atria_core::runtime::Phase::Stopped)
        })
    }

    /// The attempts of the service called `name`.
    #[cfg(test)]
    pub(crate) fn attempts_of(&self, name: &str) -> Option<Arc<Attempts>> {
        let index = self.0.registry.index(name)?;
        let entries = self.0.entries.borrow();
        entries.get(index).map(|entry| Arc::clone(&entry.attempts))
    }

    /// The demand the service called `name` heard last, and how often its demand changed.
    #[cfg(test)]
    pub(crate) fn sent(&self, name: &str) -> (Option<Demand<Wants, AnyQuery>>, u64) {
        self.0
            .registry
            .index(name)
            .and_then(|index| {
                let entries = self.0.entries.borrow();
                let entry = entries.get(index)?;
                Some((entry.sent.clone(), entry.changes))
            })
            .unwrap_or_default()
    }
}

/// What `msg status` and `stats` say of one global: its updates, what applying them cost the UI
/// thread, and an outline of its failures.
#[derive(Clone, Default)]
struct Counts {
    updates: u64,
    last: Option<Instant>,
    /// Time of the UI thread showing the updates, nanoseconds: the total and the longest.
    apply_ns: u64,
    apply_max_ns: u64,
    /// When the availability last changed.
    since: Option<Instant>,
    /// How often the availability turned unavailable; a repeat of the failure counts once.
    restarts: u32,
    /// Whether the last availability was a failure, so a repeated one counts once.
    failed: bool,
    /// The last failure's error with its source chain; kept after the service recovers.
    last_error: String,
}

impl Counts {
    /// Counts an update shown from `started` until now, and the availability it changed to.
    fn applied(&mut self, started: Instant, availability: Option<&Availability>) {
        let now = Instant::now();
        let took =
            u64::try_from(now.saturating_duration_since(started).as_nanos()).unwrap_or(u64::MAX);
        self.updates = self.updates.saturating_add(1);
        self.last = Some(now);
        self.apply_ns = self.apply_ns.saturating_add(took);
        self.apply_max_ns = self.apply_max_ns.max(took);
        let Some(availability) = availability else {
            return;
        };
        self.since = Some(now);
        let failed = matches!(availability, Availability::Unavailable { .. });
        if let Availability::Unavailable { detail, .. } = availability {
            if !self.failed {
                self.restarts = self.restarts.saturating_add(1);
            }
            self.last_error.clone_from(detail);
        }
        self.failed = failed;
    }
}

/// Why `global`'s view says it can't work in `latest` though its service `availability` is
/// available.
fn narrowed(
    global: &GlobalDef,
    latest: &Latest,
    availability: &Availability,
) -> Option<UnavailableReason> {
    (*availability == Availability::Available)
        .then(|| global.unavailable(&*latest.state))
        .flatten()
}

/// What a service that isn't available waits for, from the reason it gives; empty while it is
/// available. The error's own text, in `last_error`, names the bus name or the socket.
fn waiting_for(reason: &str) -> &'static str {
    match UnavailableReason::ALL
        .into_iter()
        .find(|known| known.as_str() == reason)
    {
        None => "",
        Some(UnavailableReason::Starting) => "its first connection",
        Some(UnavailableReason::Restarting) => "the backoff, then a new run",
        Some(UnavailableReason::NotRunning) => {
            "its backend to appear (a bus name, a socket or a device)"
        }
        Some(UnavailableReason::NoPermission) => "access that its backend refused",
        Some(UnavailableReason::InUse) => "whatever holds it alone to let it go",
        Some(UnavailableReason::NotConfigured) => "the setup it needs to appear",
        Some(UnavailableReason::NotSupported) => "nothing: its backend lacks what the global needs",
    }
}

/// What one window, `label`, counts of `global` through `usage`, as `msg why` shows it.
fn why_window(label: &str, global: &GlobalDef, usage: &Use) -> ipc::WhyWindow {
    let (reads, calls) = usage.counted();
    let mut row = ipc::WhyWindow {
        window: label.to_owned(),
        ..ipc::WhyWindow::default()
    };
    for property in reads {
        if let Some(name) = global
            .properties
            .get(property.index)
            .map(|property| property.name)
            && !row.reads.iter().any(|known| known == name)
        {
            row.reads.push(name.to_owned());
        }
    }
    for (callback, arguments) in calls {
        match global.callable(callback) {
            Some(Callable::Rate(_)) => {
                let interval = arguments
                    .first()
                    .map_or_else(String::new, |interval| typed_text(interval, "duration"));
                row.asks.push(format!("{callback}({interval})"));
            }
            Some(Callable::Query(query) | Callable::QueryAttempt(query)) => {
                let texts: Vec<String> = arguments
                    .iter()
                    .zip(&query.arguments)
                    .map(|(value, argument)| typed_text(value, &argument.slint_type))
                    .collect();
                row.asks
                    .push(format!("{}({})", query.name, texts.join(", ")));
            }
            Some(Callable::Activity(activity)) => {
                let parameters: Vec<String> = arguments
                    .iter()
                    .zip(&activity.parameters)
                    .map(|(value, parameter)| {
                        format!(
                            "{}: {}",
                            parameter.name,
                            typed_text(value, &parameter.slint_type)
                        )
                    })
                    .collect();
                row.places.push(if parameters.is_empty() {
                    activity.element.to_owned()
                } else {
                    format!("{} {{ {} }}", activity.element, parameters.join(", "))
                });
            }
            _ => {}
        }
    }
    row.asks.dedup();
    row
}

/// `value` as a config writes a literal of the Slint type `ty`.
fn typed_text(value: &Value, ty: &str) -> String {
    match value {
        Value::Number(number) if ty == "duration" => format!("{number}ms"),
        Value::Number(number) => format!("{number}"),
        Value::Bool(value) => value.to_string(),
        Value::String(text) => format!("{text:?}"),
        Value::List(items) => {
            let inner = ty
                .strip_prefix('[')
                .and_then(|ty| ty.strip_suffix(']'))
                .unwrap_or("");
            let items: Vec<String> = items.iter().map(|item| typed_text(item, inner)).collect();
            format!("[{}]", items.join(", "))
        }
        Value::Struct(fields) => {
            let mut text = String::from("{");
            for (at, (name, value)) in fields.iter().enumerate() {
                let separator = if at == 0 { " " } else { ", " };
                let _infallible = write!(text, "{separator}{name}: {}", typed_text(value, ""));
            }
            text.push_str(" }");
            text
        }
        Value::Enum { name, variant } => format!("{name}.{variant}"),
        Value::Image(_) => "image".to_owned(),
        Value::Color(Color {
            red,
            green,
            blue,
            alpha,
        }) => format!("#{red:02x}{green:02x}{blue:02x}{alpha:02x}"),
    }
}

/// A text argument as the value of a parameter of type `ty`; text when it isn't one a call
/// converts, which the action's parse then refuses.
fn text_value(ty: &str, text: &str) -> Value {
    match ty {
        "int" => text
            .parse::<i32>()
            .ok()
            .map(|n| Value::Number(f64::from(n))),
        "float" => text
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(Value::Number),
        "bool" => text.parse::<bool>().ok().map(Value::Bool),
        _ => None,
    }
    .unwrap_or_else(|| Value::String(text.into()))
}

/// The name of `known` nearest to `name`, when one is near enough to be a misspelling of it.
pub(crate) fn nearest<'a>(name: &str, known: &[&'a str]) -> Option<&'a str> {
    known
        .iter()
        .map(|candidate| (distance(name, candidate), *candidate))
        .filter(|(distance, candidate)| *distance <= (candidate.chars().count() / 3).max(1))
        .min()
        .map(|(_, candidate)| candidate)
}

/// The edit distance between `a` and `b`, by characters, case ignored.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, left) in a.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, right) in b.iter().enumerate() {
            let substitute = previous
                .get(j)
                .copied()
                .unwrap_or(usize::MAX)
                .saturating_add(usize::from(left != right));
            let insert = current
                .get(j)
                .copied()
                .unwrap_or(usize::MAX)
                .saturating_add(1);
            let delete = previous
                .get(j + 1)
                .copied()
                .unwrap_or(usize::MAX)
                .saturating_add(1);
            current.push(substitute.min(insert).min(delete));
        }
        previous = current;
    }
    previous.last().copied().unwrap_or(0)
}

/// A snapshot of nothing, for a global whose service doesn't run.
fn idle() -> Latest {
    Latest {
        state: Arc::new(()),
        answers: Arc::default(),
        failures: Arc::default(),
    }
}

/// What a global's view and functions share on the UI thread.
struct Shared {
    /// Its contexts, which keep the state it showed last for its functions over the state.
    contexts: Contexts,
    /// Counts the states it showed: a binding that calls a function over the state reads it, so
    /// it runs again at each.
    shown: Pin<Rc<Property<u32>>>,
    /// The state it showed last; `None` for the view's default.
    state: RefCell<Option<Arc<dyn Any + Send + Sync>>>,
}

/// The scale of the window a binding runs in, which a binding that asks depends on; 1 for a
/// window that is gone.
fn window_scale(window: &slint::Weak<ComponentInstance>) -> f32 {
    window
        .upgrade()
        .map_or(1.0, |instance| instance.window().scale_factor())
}

/// A global's callback, answered in a window.
type Answerer = Box<dyn Fn(&[slint_interpreter::Value]) -> slint_interpreter::Value>;

/// A rate ask's handler: it marks the call live, and answers with the shared property, never
/// the window's copy, which a plain read would count.
fn rate_handler(name: &'static str, common: Option<linked::Common>, usage: &Rc<Use>) -> Answerer {
    let usage = Rc::downgrade(usage);
    Box::new(move |args| {
        let Some(mut values) = convert::arguments(args) else {
            return slint_interpreter::Value::Void;
        };
        if let Some(usage) = usage.upgrade() {
            usage.touch(name, &values);
        }
        convert::wipe(&mut values);
        common
            .as_ref()
            .map_or(slint_interpreter::Value::Void, |common| {
                common.as_ref().get()
            })
    })
}

/// A function's handler: it answers at once, with the global's contexts, and asks the service
/// nothing.
fn function_handler(
    instance: &ComponentInstance,
    definition: &Rc<Definition>,
    global_at: usize,
    at: Option<usize>,
    shared: Option<Rc<Shared>>,
    usage: &Rc<Use>,
) -> Answerer {
    let (Some(at), Some(shared)) = (at, shared) else {
        return Box::new(|_| slint_interpreter::Value::Void);
    };
    let definition = Rc::clone(definition);
    let window = instance.as_weak();
    let usage = Rc::downgrade(usage);
    Box::new(move |args| {
        let Some(mut values) = convert::arguments(args) else {
            return slint_interpreter::Value::Void;
        };
        let scale = window_scale(&window);
        let function =
            global_of(&definition, global_at).and_then(|global| global.functions.get(at));
        if function.is_some_and(|function| function.over_state) {
            // the binding depends on the states shown, and runs again at the next
            shared.shown.as_ref().get();
        }
        let answer = function.map(|function| function.call(&shared.contexts, &values, scale));
        // the call counts as a read of what the answer reads; a list keeps its model, so a `for`
        // over it keeps the rows that stay at the next state
        let model = function
            .filter(|function| !function.reads.is_empty() || function.over_state)
            .zip(usage.upgrade())
            .and_then(|(function, usage)| {
                let is_list = matches!(answer, Some(Ok(Value::List(_))));
                usage.function_model(
                    function.name,
                    &values,
                    scale,
                    !function.reads.is_empty(),
                    is_list,
                )
            });
        convert::wipe(&mut values);
        match (answer, model) {
            (Some(Ok(Value::List(items))), Some(model)) => {
                let rows: Vec<_> = items
                    .iter()
                    .map(|item| convert::to_slint(item, None))
                    .collect();
                convert::replacing_rows_into(&model, &rows)
            }
            (Some(Ok(value)), _) => convert::to_slint(&value, None),
            (Some(Err(error)), _) => {
                warn!(error = &error as &dyn std::error::Error, "a function call");
                slint_interpreter::Value::Void
            }
            (None, _) => slint_interpreter::Value::Void,
        }
    })
}

/// A function's attempt: worked out at once from the state the windows show, as the function's
/// answer is; a function over the state runs its binding again at every new state.
fn function_attempt_handler(
    instance: &ComponentInstance,
    definition: &Rc<Definition>,
    global_at: usize,
    at: Option<usize>,
    shared: Option<Rc<Shared>>,
    usage: &Rc<Use>,
) -> Answerer {
    let (Some(at), Some(shared)) = (at, shared) else {
        return Box::new(|_| slint_interpreter::Value::Void);
    };
    let definition = Rc::clone(definition);
    let window = instance.as_weak();
    let usage = Rc::downgrade(usage);
    Box::new(move |args| {
        let Some(mut values) = convert::arguments(args) else {
            return slint_interpreter::Value::Void;
        };
        let scale = window_scale(&window);
        let global = global_of(&definition, global_at);
        let function = global.and_then(|global| global.functions.get(at));
        if let (Some(function), Some(attempt), Some(usage)) = (
            function,
            function.and_then(|function| function.attempt),
            usage.upgrade(),
        ) && !function.reads.is_empty()
        {
            // the call counts as a read of what the answer reads
            usage.touch_scaled(attempt, &values, scale);
        }
        if function.is_some_and(|function| function.over_state) {
            // the binding depends on the states shown, and runs again at the next
            shared.shown.as_ref().get();
        }
        let attempt =
            function.map(|function| function.call_attempt(&shared.contexts, &values, scale));
        convert::wipe(&mut values);
        match (global.and_then(|global| global.attempts.as_ref()), attempt) {
            (Some(attempts), Some(Ok(attempt))) => {
                convert::to_slint(&attempts.value(&attempt), None)
            }
            (_, Some(Err(error))) => {
                warn!(
                    error = &error as &dyn std::error::Error,
                    "a function's attempt call"
                );
                slint_interpreter::Value::Void
            }
            _ => slint_interpreter::Value::Void,
        }
    })
}

/// Moves the point `x`, `y` of a [`WINDOW_POINT`](atria_core::definition::Callback::WINDOW_POINT)
/// action's arguments from the window's coordinates by `origin`, the window's place in the layout.
fn into_layout(action: &ActionDef, values: &mut [Value], origin: (f64, f64)) {
    for (name, by) in [("x", origin.0), ("y", origin.1)] {
        let at = action
            .arguments
            .iter()
            .position(|argument| argument.name == name);
        if let Some(Value::Number(pixels)) = at.and_then(|at| values.get_mut(at)) {
            *pixels += by;
        }
    }
}

/// A call of an action's callback from a window.
struct Called<'a> {
    definition: &'a Rc<Definition>,
    global_at: usize,
    at: usize,
    /// The window's uses of the action's service.
    own: &'a [Rc<Use>],
    id: WindowId,
    window: &'a slint::Weak<ComponentInstance>,
}

/// An action on its way to its service while it waits for an activation token.
struct Queued {
    definition: Rc<Definition>,
    sent: Sent,
    values: Vec<Value>,
    /// The window that sent it, for an action that activates: the token is asked for it.
    activates: Option<slint::Weak<ComponentInstance>>,
    /// What keeps its window counting, taken when it is sent.
    hold: Cell<Option<Hold>>,
}

impl Drop for Queued {
    fn drop(&mut self) {
        // an argument may be a passphrase
        convert::wipe(&mut self.values);
    }
}

/// An action that waits for its activation token. Dropped unanswered, it goes without one, so
/// the actions behind it don't wait for ever.
struct Token {
    services: Weak<Inner>,
    queued: Option<Queued>,
}

impl Token {
    fn done(&mut self, token: Option<String>) {
        if let (Some(inner), Some(queued)) = (self.services.upgrade(), self.queued.take()) {
            Services(inner).activated(&queued, token);
        }
    }
}

impl Drop for Token {
    fn drop(&mut self) {
        self.done(None);
    }
}

/// Where an action goes: its place in the definition, and the service.
#[derive(Clone, Copy)]
struct Sent {
    global_at: usize,
    at: usize,
    service: usize,
}

/// The global at `at` of `definition`.
fn global_of(definition: &Definition, at: usize) -> Option<&GlobalDef> {
    definition.globals.get(at)
}

/// The registered global the interpreter calls `name`: the name itself, or the global whose
/// name a mangled one (`Clipboard-16`) carries, which a global the root doesn't export gets.
fn resolve(tables: &Tables, name: &str) -> Option<&'static str> {
    let known = |name: &str| {
        tables
            .globals()
            .find_map(|(global, _)| (global == name).then_some(global))
    };
    known(name).or_else(|| {
        let (base, number) = name.rsplit_once('-')?;
        number
            .bytes()
            .all(|byte| byte.is_ascii_digit())
            .then(|| known(base))?
    })
}

/// What a window definition references.
#[derive(Debug, Default)]
pub(crate) struct References {
    /// Every global its code or its handlers reference: what keeps their services running.
    pub(crate) all: BTreeSet<&'static str>,
    /// The ones its windows connect: those its code references and the root exports.
    pub(crate) connects: BTreeSet<&'static str>,
}
