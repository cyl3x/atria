//! The services as windows meet them, with core's sample service and the clock on a real services
//! thread, and windows on Slint's testing backend: lifetime by reference, demand from reads, asks
//! and activities, the reload freeze, publishing, actions and events.

use std::assert_matches;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use atria_core::definition::Service as _;
use atria_core::runtime::ServicesThread;
use atria_framework::{ShellWindow as _, WindowId};
use atria_ipc::Selector;
use i_slint_core::properties::ChangeTracker;
use slint::{ComponentHandle as _, Model as _};
use slint_interpreter::{ComponentDefinition, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use super::hold::After;
use super::{Activation, Delivery, Held, Services};
use crate::bridge::{Context, Kind, Window};
use crate::commands::{Command, Commands};
use crate::config;
use crate::library::Library;
use crate::registry::Registry;

#[path = "../../../../base/core/tests/sample/service.rs"]
pub(crate) mod sample;

use sample::{Backend, Level, Magnified, Sample, SampleHold, SampleServer, SampleView};

/// Slint's testing backend on this thread, once: it refuses a second initialisation.
pub(crate) fn testing_backend() {
    thread_local! {
        static BACKEND: Cell<bool> = const { Cell::new(false) };
    }
    if !BACKEND.replace(true) {
        i_slint_backend_testing::init_no_event_loop();
    }
}

/// Tokens the compositor would give, without one.
struct Tokens;

impl Activation for Tokens {
    fn request(&self, _window: &slint::Window, done: Box<dyn FnOnce(Option<String>)>) {
        done(Some("token".into()));
    }
}

type Done = Box<dyn FnOnce(Option<String>)>;

/// Tokens that come when the test hands them out.
#[derive(Default)]
struct Later(RefCell<Vec<Done>>);

impl Activation for Later {
    fn request(&self, _window: &slint::Window, done: Box<dyn FnOnce(Option<String>)>) {
        self.0.borrow_mut().push(done);
    }
}

/// Frames as the platform gives a window: the hooks that wait for the next one, and how often one
/// was asked for.
#[derive(Default)]
struct Frames {
    hooks: RefCell<Vec<Box<dyn FnOnce()>>>,
    asked: Cell<usize>,
}

impl Frames {
    fn connect(window: &Window) -> Rc<Self> {
        let frames = Rc::new(Self::default());
        let (hooks, asked) = (Rc::clone(&frames), Rc::clone(&frames));
        window.connect_frames(
            move |_, hook| hooks.hooks.borrow_mut().push(hook),
            move |_| asked.asked.update(|n| n + 1),
        );
        frames
    }

    /// A frame: what waited for it runs.
    fn draw(&self) {
        let hooks = std::mem::take(&mut *self.hooks.borrow_mut());
        for hook in hooks {
            hook();
        }
    }
}

/// The sample service, the clock and power on a services thread of their own, and what they tell.
struct Rig {
    thread: Option<ServicesThread>,
    services: Services,
    commands: Commands,
    queue: UnboundedReceiver<Command>,
    library: Rc<Library>,
    backend: Arc<Backend>,
    deliveries: Vec<Delivery>,
    /// How often the services thread told the UI thread that an attempt changed.
    attempt_wakes: usize,
    /// The test's own timers, which its waits poll on.
    timers: tokio::runtime::Runtime,
}

impl Rig {
    fn new() -> Self {
        testing_backend();
        let backend = Arc::new(Backend::default());
        let mut registry = Registry::default();
        registry.add::<Sample>(Arc::clone(&backend)).unwrap();
        registry.add::<atria_clock::Clock>(()).unwrap();
        // a bus nobody listens on: the services are unavailable, and their demand still reaches
        // them
        registry
            .add::<atria_network::Network>(atria_network::NetworkConfig::new(
                atria_network::Backends {
                    system_bus: "unix:path=/nonexistent/atria-test-bus".into(),
                    traffic: "/nonexistent/atria-test-net-dev".into(),
                },
            ))
            .unwrap();
        registry
            .add::<atria_power::Power>(atria_power::Backends {
                system_bus: "unix:path=/nonexistent/atria-test-bus".into(),
                leases: None,
            })
            .unwrap();
        let thread = ServicesThread::start().unwrap();
        let (commands, queue) = Commands::new();
        let registry = Rc::new(registry);
        let library = Rc::new(registry.library());
        let services = Services::new(registry, thread.services(), commands.clone());
        services.set_activation(Rc::new(Tokens));
        Self {
            thread: Some(thread),
            services,
            commands,
            queue,
            library,
            backend,
            deliveries: Vec::new(),
            attempt_wakes: 0,
            timers: tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap(),
        }
    }

    /// The window definitions of `source`, a config's `shell.slint`.
    fn compile(&self, source: &str) -> Vec<ComponentDefinition> {
        config::compile_source(source, &self.library)
            .unwrap_or_else(|errors| panic!("{errors:?}"))
            .windows
    }

    /// Loads `source`: the services its windows reference start, and its kinds are returned.
    fn load(&self, source: &str) -> Vec<Kind> {
        let windows = self.compile(source);
        self.services.load(&windows);
        let context = Rc::new(Context {
            commands: self.commands.clone(),
            services: self.services.clone(),
            events: self.services.event_names(),
            library: Vec::new(),
            deferrals: crate::deferrals::Deferrals::default(),
            shared: None,
            config_dir: std::path::PathBuf::new(),
        });
        windows
            .into_iter()
            .map(|definition| Kind::new(definition, Rc::clone(&context)))
            .collect()
    }

    /// Handles what the services told until `done` holds, at most 5 s.
    fn pump_until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            while let Ok(command) = self.queue.try_recv() {
                self.handle(command);
            }
            ChangeTracker::run_change_handlers();
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "waited 5 s for {what}");
            // what a service's backend saw tells no command, so the wait polls it too
            let queue = &mut self.queue;
            let waited = self.timers.block_on(async {
                tokio::time::timeout(Duration::from_millis(5), queue.recv()).await
            });
            if let Ok(Some(command)) = waited {
                self.handle(command);
            }
        }
    }

    /// What the UI thread does with a command a service or its attempts sent.
    fn handle(&mut self, command: Command) {
        match command {
            Command::Service {
                service,
                run,
                update,
            } => self
                .deliveries
                .extend(self.services.update(service, run, update)),
            Command::Attempts(service) => {
                self.attempt_wakes += 1;
                self.services.attempts_changed(service);
            }
            _ => {}
        }
    }

    /// How often the sample's backend was called `call`.
    fn calls(&self, call: &str) -> usize {
        self.backend
            .calls()
            .iter()
            .filter(|made| **made == call)
            .count()
    }

    /// The sample's demand as it heard it last: whether the server is placed, the hold's
    /// joined linger, and `load`'s rate.
    fn heard(&self) -> (bool, Option<Duration>, Option<Duration>) {
        let (demand, _) = self.services.sent("sample");
        let demand = demand.unwrap_or_default();
        (
            demand.placed::<SampleServer>().is_some(),
            demand.placed::<SampleHold>().map(|hold| hold.linger),
            demand.rate(SampleView::LOAD),
        )
    }

    /// How often the sample's demand changed.
    fn changes(&self) -> u64 {
        self.services.sent("sample").1
    }

    /// Whether the sample's global shows it available.
    fn sample_available(&self) -> bool {
        self.services
            .status()
            .iter()
            .any(|service| service.global == "Sample" && service.available == Some(true))
    }

    /// Handles what the services tell for `time`.
    fn pump_for(&mut self, time: Duration) {
        let started = Instant::now();
        self.pump_until("a moment", |_| started.elapsed() >= time);
    }

    /// The first delivery of `name`, once one came.
    fn delivery(&mut self, name: &str) -> &Delivery {
        self.pump_until(name, |rig| {
            rig.deliveries.iter().any(|delivery| delivery.name == name)
        });
        self.deliveries
            .iter()
            .find(|delivery| delivery.name == name)
            .unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            thread.stop();
        }
    }
}

/// A window of the kind called `name`.
fn build(kinds: &[Kind], name: &str) -> Window {
    kinds
        .iter()
        .find(|kind| atria_framework::WindowKind::name(*kind) == name)
        .unwrap_or_else(|| panic!("no kind {name}"))
        .build()
        .unwrap()
}

/// What the runtime does to a `Logic` after a command: build its rows, run the change
/// handlers, settle.
fn walk(window: &Window) {
    window.instantiate();
    ChangeTracker::run_change_handlers();
    window.settle();
}

/// What a frame does to a shown window: evaluate what changed, then the frame hook settles.
fn frame(window: &Window) {
    ChangeTracker::run_change_handlers();
    window.settle();
}

fn number(window: &Window, property: &str) -> f64 {
    match window.instance().get_property(property) {
        Ok(Value::Number(number)) => number,
        other => panic!("{property}: {other:?}"),
    }
}

fn flag(window: &Window, property: &str) -> bool {
    match window.instance().get_property(property) {
        Ok(Value::Bool(flag)) => flag,
        other => panic!("{property}: {other:?}"),
    }
}

fn set_state(window: &Window, on: bool) {
    window
        .instance()
        .set_global_property("State", "on", Value::Bool(on))
        .unwrap();
}

/// A reload into `source` as the runtime does it, with or without the freeze: the services the
/// new windows reference start, the old window goes in the swap, the unreferenced stop, the
/// `Logic` is walked, and the thaw sends what changed.
fn reload(rig: &Rig, old: Window, source: &str, freeze: bool) -> Window {
    let kinds = rig.load(source);
    let freeze = freeze.then(|| rig.services.freeze());
    drop(old);
    let window = kinds[0].build().unwrap();
    window.set_shown(true);
    rig.services.settle_lifetime();
    walk(&window);
    if let Some(freeze) = freeze {
        rig.services.thaw(freeze);
    }
    window
}

const LOGIC_IF: &str = r#"
    import { Logic } from "@atria/lib.slint";
    import { SampleServer } from "@atria/sample.slint";
    export global State { in-out property <bool> on; }
    export component Shown inherits Logic {
        if State.on: SampleServer {}
    }
"#;

#[test]
fn an_activity_under_if_in_a_logic_starts_and_stops_after_each_walk() {
    let mut rig = Rig::new();
    let window = rig.load(LOGIC_IF)[0].build().unwrap();
    window.set_shown(true);
    walk(&window);
    assert!(
        rig.services.running("sample"),
        "the element starts its global"
    );
    assert!(!rig.heard().0);
    set_state(&window, true);
    walk(&window);
    assert!(rig.heard().0, "the walk built the row");
    rig.pump_until("serve", |rig| rig.calls("serve") == 1);
    set_state(&window, false);
    walk(&window);
    assert!(!rig.heard().0);
    rig.pump_until("unserve", |rig| rig.calls("unserve") == 1);
}

#[test]
fn an_element_is_live_as_soon_as_its_window_is_made() {
    // the interpreter evaluates the element's probe once the global's handler is set, before any
    // frame or walk: what a `Logic`, which never draws, relies on
    let rig = Rig::new();
    let window = rig.load(SERVER)[0].build().unwrap();
    window.set_shown(true);
    window.settle();
    assert!(rig.heard().0);
}

const HIDDEN_IF: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { SampleHold } from "@atria/sample.slint";
    export global State { in-out property <bool> on: true; }
    export component Shown inherits LayerWindow {
        starts-hidden: true;
        if State.on: SampleHold {}
    }
"#;

#[test]
fn a_window_shown_again_counts_what_its_first_frame_finds() {
    let rig = Rig::new();
    let window = rig.load(HIDDEN_IF)[0].build().unwrap();
    window.instantiate();
    window.settle();
    assert_eq!(rig.heard().1, None, "a hidden window counts nothing");
    let before = rig.changes();
    set_state(&window, false);
    window.set_shown(true);
    assert_eq!(rig.heard().1, None, "not the row a hidden window kept");
    // the frame rebuilds the rows before its hook settles
    window.instantiate();
    frame(&window);
    assert_eq!(rig.heard().1, None);
    assert_eq!(rig.changes(), before, "no start of a frame's length");
    set_state(&window, true);
    window.instantiate();
    frame(&window);
    assert_eq!(rig.heard().1, Some(Duration::ZERO));
}

const HOLDS: &str = r#"
    import { Logic } from "@atria/lib.slint";
    import { SampleHold } from "@atria/sample.slint";
    export component Short inherits Logic { SampleHold { linger: 300ms; } }
    export component Long inherits Logic { SampleHold { linger: 900ms; } }
"#;

#[test]
fn two_instances_join_and_the_last_to_go_ends_the_activity() {
    let rig = Rig::new();
    let kinds = rig.load(HOLDS);
    let short = build(&kinds, "Short");
    let long = build(&kinds, "Long");
    for window in [&short, &long] {
        window.set_shown(true);
        walk(window);
    }
    assert_eq!(
        rig.heard().1,
        Some(Duration::from_millis(900)),
        "joined at the largest"
    );
    drop(long);
    assert_eq!(rig.heard().1, Some(Duration::from_millis(300)));
    drop(short);
    assert_eq!(rig.heard().1, None);
}

const SERVER: &str = r#"
    import { Logic } from "@atria/lib.slint";
    import { SampleServer } from "@atria/sample.slint";
    export component Shown inherits Logic { SampleServer {} }
"#;

const SERVER_AGAIN: &str = r#"
    import { Logic } from "@atria/lib.slint";
    import { SampleServer } from "@atria/sample.slint";
    export component Again inherits Logic {
        in property <int> unrelated: 2;
        SampleServer {}
    }
"#;

#[test]
fn a_reload_keeps_an_unchanged_activity_without_a_stop_and_a_start() {
    let mut rig = Rig::new();
    let window = rig.load(SERVER)[0].build().unwrap();
    window.set_shown(true);
    walk(&window);
    rig.pump_until("serve", |rig| rig.calls("serve") == 1);
    let before = rig.changes();
    let window = reload(&rig, window, SERVER_AGAIN, true);
    assert_eq!(rig.changes(), before, "frozen: the service heard nothing");
    assert!(rig.heard().0);
    // an action comes after the demand the service heard before it
    rig.services
        .send_internal("Sample", "reconnect", &[])
        .unwrap();
    rig.pump_until("reconnect", |rig| rig.calls("reconnect") == 1);
    assert_eq!((rig.calls("serve"), rig.calls("unserve")), (1, 0));
    // without the freeze the old window's going is sent before the new one's coming
    let _window = reload(&rig, window, SERVER, false);
    assert_eq!(rig.changes(), before + 2);
}

const BOTH: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    import { Clock } from "@atria/clock.slint";
    export component Shown inherits LayerWindow {
        out property <int> items: Sample.items.length;
        out property <float> now: Clock.now;
    }
"#;

const NEITHER: &str = r#"
    import { LayerWindow, Logic } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    // imported, never used: an import alone references nothing
    export component Plain inherits Logic { }
"#;

const LOCK_ONLY: &str = r#"
    import { LockWindow } from "@atria/lib.slint";
    export component Locked inherits LockWindow { }
"#;

#[test]
fn a_service_runs_while_a_loaded_window_references_it_or_a_kind_needs_it() {
    let mut rig = Rig::new();
    assert!(!rig.services.running("sample") && !rig.services.running("clock"));
    let window = rig.load(BOTH)[0].build().unwrap();
    assert!(rig.services.running("sample") && rig.services.running("clock"));
    let window = reload(&rig, window, NEITHER, true);
    assert!(!rig.services.running("sample") && !rig.services.running("clock"));
    // its stop ends before a later start
    rig.pump_until("the stops", |rig| {
        rig.services.stopped("sample") && rig.services.stopped("clock")
    });
    // `Levels` runs with a lock window though no window names it, and shares its actor with
    // `Sample`
    let _window = reload(&rig, window, LOCK_ONLY, true);
    assert!(rig.services.running("sample"), "needed with `LockWindow`");
    assert!(!rig.services.running("clock"));
}

#[test]
fn a_start_during_a_stop_waits_for_the_stop() {
    let mut rig = Rig::new();
    let window = rig.load(BOTH)[0].build().unwrap();
    let window = reload(&rig, window, NEITHER, true);
    assert!(!rig.services.running("sample"));
    // referenced again before its stop has ended: the start waits for it
    let _window = reload(&rig, window, BOTH, true);
    assert!(!rig.services.running("sample"), "waits for the stop");
    rig.pump_until("the restart", |rig| rig.services.running("sample"));
}

const RATES: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleItem, SampleLevel } from "@atria/sample.slint";
    export component Asks inherits LayerWindow {
        in property <duration> every: 1s;
        out property <float> total: Sample.load-every(root.every).total;
    }
    export component Reads inherits LayerWindow {
        out property <float> total: Sample.load.total;
    }
    export component Rows inherits LayerWindow {
        out property <[SampleItem]> items: Sample.items;
        public function loud(id: string) { Sample.set-level(id, SampleLevel.loud); }
    }
"#;

#[test]
fn a_rate_ask_joins_with_a_plain_read_at_the_shortest_interval() {
    let rig = Rig::new();
    let kinds = rig.load(RATES);
    let asks = build(&kinds, "Asks");
    let reads = build(&kinds, "Reads");
    asks.set_shown(true);
    number(&asks, "total");
    frame(&asks);
    assert_eq!(rig.heard().2, Some(Duration::from_secs(1)), "the ask alone");
    asks.instance()
        .set_property("every", Value::Number(5000.0))
        .unwrap();
    number(&asks, "total");
    frame(&asks);
    assert_eq!(
        rig.heard().2,
        Some(Duration::from_secs(5)),
        "a lone slower ask: the window's copy isn't read"
    );
    reads.set_shown(true);
    number(&reads, "total");
    frame(&reads);
    assert_eq!(
        rig.heard().2,
        Some(Duration::from_secs(2)),
        "the plain read's default is shorter"
    );
    reads.set_shown(false);
    assert_eq!(
        rig.heard().2,
        Some(Duration::from_secs(5)),
        "a hidden window counts nothing"
    );
}

fn model(window: &Window) -> slint::ModelRc<Value> {
    match window.instance().get_property("items") {
        Ok(Value::Model(model)) => model,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_lists_rows_are_kept_in_place_and_every_window_shows_one_value() {
    let mut rig = Rig::new();
    let kinds = rig.load(RATES);
    let rows = build(&kinds, "Rows");
    let other = build(&kinds, "Rows");
    rig.pump_until("the items", |_| model(&rows).row_count() == 2);
    let before = model(&rows);
    assert!(before == model(&other), "one model for every window");
    let second = before.row_data(1);
    rows.instance()
        .invoke("loud", &[Value::String("a".into())])
        .unwrap();
    let level = |row: Option<Value>| {
        row.as_ref()
            .and_then(|row| crate::bridge::field(row, "level").cloned())
    };
    rig.pump_until("the loud row", |_| {
        level(model(&rows).row_data(0))
            == Some(Value::EnumerationValue("SampleLevel".into(), "loud".into()))
    });
    assert!(before == model(&rows), "the list stays the model it was");
    assert_eq!(before.row_data(1), second, "a row that didn't change stays");
}

#[test]
fn an_internal_action_is_sent_by_its_name() {
    let mut rig = Rig::new();
    let window = build(&rig.load(RATES), "Rows");
    window
        .instance()
        .invoke("loud", &[Value::String("a".into())])
        .unwrap();
    assert!(rig.services.caller("Sample").is_some());
    rig.services
        .send_internal("Sample", "reconnect", &[])
        .unwrap();
    assert_eq!(
        rig.services.caller("Sample"),
        None,
        "an event that answers it goes to no window in particular"
    );
    rig.pump_until("reconnect", |rig| rig.calls("reconnect") == 1);
    let refusal = rig
        .services
        .send_internal("Sample", "set-level", &[])
        .unwrap_err();
    assert_eq!(
        refusal.code,
        atria_ipc::ErrorCode::NotFound,
        "a callback is no internal action"
    );
    let refusal = rig
        .services
        .send_internal("Sample", "reconect", &[])
        .unwrap_err();
    assert_eq!(refusal.hints, ["did you mean `reconnect`?"]);
    let refusal = rig
        .services
        .send_internal("Sampel", "reconnect", &[])
        .unwrap_err();
    assert_eq!(refusal.hints, ["did you mean `Sample`?"]);
    let refusal = rig
        .services
        .send_internal("Sample", "reconnect", &["now".into()])
        .unwrap_err();
    assert_eq!(refusal.code, atria_ipc::ErrorCode::BadArguments);
    assert_eq!(refusal.message, "`reconnect` takes 0 arguments, not 1");
}

const EVENTS: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleLevel } from "@atria/sample.slint";
    export component First inherits LayerWindow {
        out property <int> loud-at-event: -1;
        callback sample-level-changed(id: string, level: SampleLevel);
        sample-level-changed(id, level) => { root.loud-at-event = Sample.loud.length; }
        callback sample-opened(id: string);
        public function loud(id: string) { Sample.set-level(id, SampleLevel.loud); }
    }
    export component Second inherits LayerWindow {
        callback sample-opened(id: string);
        public function open(id: string) { Sample.open(id); }
    }
"#;

#[test]
fn the_focused_output_is_what_a_running_available_service_names() {
    let mut rig = Rig::new();
    let first = build(&rig.load(EVENTS), "First");
    assert_eq!(rig.services.focused_output(), None, "nothing names one yet");
    first
        .instance()
        .invoke("loud", &[Value::String("a".into())])
        .unwrap();
    rig.delivery("sample-level-changed");
    assert_eq!(rig.services.focused_output().as_deref(), Some("Alpha"));
}

#[test]
fn an_event_reaches_the_window_after_the_state_that_caused_it() {
    let mut rig = Rig::new();
    let first = build(&rig.load(EVENTS), "First");
    first
        .instance()
        .invoke("loud", &[Value::String("a".into())])
        .unwrap();
    let delivery = rig.delivery("sample-level-changed");
    assert_eq!(delivery.reply_to, None, "to the focused output's window");
    let (name, arguments) = (delivery.name.clone(), delivery.arguments.clone());
    first.deliver(&name, &arguments).unwrap().unwrap();
    assert_eq!(number(&first, "loud-at-event"), 1.0, "the state came first");
    assert_eq!(rig.backend.levels(), [("a".to_owned(), Level::Loud)]);
    assert!(
        first.deliver(&name, &[Value::Bool(true)]).unwrap().is_err(),
        "arguments of other types are refused, not passed"
    );
    assert!(first.deliver("sample-nothing", &[]).is_none());
}

#[test]
fn a_reply_answers_the_window_that_called_and_an_action_gets_its_token() {
    let mut rig = Rig::new();
    let kinds = rig.load(EVENTS);
    let _first = build(&kinds, "First");
    let second = build(&kinds, "Second");
    // `Open` is dropped while the service is unavailable: it waits for the first connection
    rig.pump_until("the sample available", |rig| {
        rig.services
            .status()
            .iter()
            .any(|service| service.global == "Sample" && service.available == Some(true))
    });
    second
        .instance()
        .invoke("open", &[Value::String("b".into())])
        .unwrap();
    let reply_to = rig.delivery("sample-opened").reply_to;
    assert_eq!(reply_to, Some(WindowId::of(second.window())));
    assert_eq!(
        rig.backend.opened(),
        [("b".to_owned(), Some("token".to_owned()))]
    );
}

const ACT: &str = r#"
    import { Logic } from "@atria/lib.slint";
    import { Sample, SampleServer } from "@atria/sample.slint";
    export global State { in-out property <bool> on; }
    export component Shown inherits Logic {
        if State.on: SampleServer {}
        public function rescan() { Sample.rescan(); }
    }
"#;

#[test]
fn an_action_finds_the_demand_set_just_before_it() {
    let mut rig = Rig::new();
    let window = rig.load(ACT)[0].build().unwrap();
    window.set_shown(true);
    walk(&window);
    set_state(&window, true);
    // the rows are built, as a frame or a walk builds them, and nothing settled the window yet
    window.instantiate();
    ChangeTracker::run_change_handlers();
    assert!(!rig.heard().0);
    window.instance().invoke("rescan", &[]).unwrap();
    assert!(rig.heard().0, "settled before the action");
    rig.pump_until("rescan", |rig| rig.calls("rescan") == 1);
    let calls = rig.backend.calls();
    let serve = calls.iter().position(|call| *call == "serve");
    let rescan = calls.iter().position(|call| *call == "rescan");
    assert!(serve < rescan, "the work came first: {calls:?}");
}

const QUERIES: &str = r#"
    import { AttemptStatus, LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleLevel } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        in property <string> text: "Be";
        out property <int> found: Sample.lookup(root.text).length;
        out property <bool> pending: Sample.lookup-attempt(root.text).status != AttemptStatus.done;
        out property <string> name: Sample.level-name(SampleLevel.loud);
    }
"#;

#[test]
fn a_query_is_asked_while_a_binding_calls_it_and_a_function_asks_nothing() {
    let mut rig = Rig::new();
    let window = rig.load(QUERIES)[0].build().unwrap();
    window.set_shown(true);
    assert_eq!(
        window.instance().get_property("name"),
        Ok(Value::String("loud".into())),
        "answered at once"
    );
    assert!(flag(&window, "pending"));
    assert_eq!(number(&window, "found"), 0.0);
    frame(&window);
    rig.pump_until("the answer", |_| number(&window, "found") > 0.5);
    assert!(!flag(&window, "pending"));
    assert_eq!(rig.calls("look up"), 1);
    let (demand, _) = rig.services.sent("sample");
    assert_eq!(
        demand.unwrap().queries.len(),
        1,
        "the function isn't an ask"
    );
    window.set_shown(false);
    rig.pump_until("forget", |rig| rig.calls("forget") == 1);
}

const LABELLED: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        Rectangle {
            accessible-role: text;
            accessible-id: "found";
            accessible-label: "\{Sample.lookup("Be").length}";
        }
    }
"#;

#[test]
fn a_label_read_for_the_elements_asks_without_another_frame() {
    let mut rig = Rig::new();
    let window = rig.load(LABELLED)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    let (demand, _) = rig.services.sent("sample");
    assert!(
        demand.unwrap_or_default().queries.is_empty(),
        "nothing read it yet"
    );
    // a binding nothing drew evaluates when a client reads it, and no frame follows
    crate::elements::find(&window, "labelled", None, &Selector::default(), &|_| None);
    let (demand, _) = rig.services.sent("sample");
    assert_eq!(demand.unwrap_or_default().queries.len(), 1);
    rig.pump_until("the answer", |_| {
        crate::elements::find(&window, "labelled", None, &Selector::default(), &|_| None)
            .iter()
            .any(|(element, _)| element.label != "0")
    });
}

const SEARCH: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleLevel } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        out property <int> found: Sample.search("Be").length;
        out property <bool> loud: Sample.search("Be")[0].level == SampleLevel.loud;
        public function make-loud(id: string) { Sample.set-level(id, SampleLevel.loud); }
    }
"#;

#[test]
fn a_function_over_the_state_answers_at_once_and_again_at_every_state() {
    let mut rig = Rig::new();
    let window = rig.load(SEARCH)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    rig.pump_until("the first state", |_| number(&window, "found") > 0.5);
    assert!(!flag(&window, "loud"));
    window
        .instance()
        .invoke("make-loud", &[Value::String("b".into())])
        .unwrap();
    rig.pump_until("the next state", |_| flag(&window, "loud"));
    let (demand, _) = rig.services.sent("sample");
    assert!(
        demand.unwrap_or_default().queries.is_empty(),
        "a function asks nothing"
    );
}

const SEARCH_ATTEMPT: &str = r#"
    import { AttemptStatus, LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleAttempt } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        in property <string> text: "Be";
        out property <SampleAttempt> attempt: Sample.search-attempt(root.text);
        out property <int> status: root.attempt.status == AttemptStatus.busy ? 1
            : root.attempt.status == AttemptStatus.done ? 2
            : root.attempt.status == AttemptStatus.failed ? 3 : 0;
    }
"#;

#[test]
fn a_function_over_the_states_attempt_is_worked_out_from_the_state_in_the_frame() {
    let mut rig = Rig::new();
    let window = rig.load(SEARCH_ATTEMPT)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    rig.pump_until("the first state", |_| status(&window) == 2);
    window
        .instance()
        .set_property("text", Value::String("Zeta".into()))
        .unwrap();
    assert_eq!(
        status(&window),
        3,
        "no item matches: failed, in the frame that asks"
    );
    let (demand, _) = rig.services.sent("sample");
    assert!(
        demand.unwrap_or_default().queries.is_empty(),
        "a function's attempt asks the service nothing"
    );
}

const CLOCK: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Clock } from "@atria/clock.slint";
    export component Shown inherits LayerWindow {
        out property <float> now: Clock.now-every(1s);
        out property <string> year: Clock.format(0, "%Y");
    }
"#;

#[test]
fn the_clocks_rate_ask_and_function_reach_it_as_any_service() {
    let mut rig = Rig::new();
    let window = rig.load(CLOCK)[0].build().unwrap();
    window.set_shown(true);
    let first = number(&window, "now");
    assert!(first > 0.0, "the state before the first tick is the time");
    assert_matches!(window.instance().get_property("year"), Ok(Value::String(year)) if year == "1970");
    frame(&window);
    let now = atria_clock::Clock::definition().globals[0]
        .properties
        .iter()
        .position(|property| property.name == "now")
        .unwrap();
    let rate = rig
        .services
        .sent("clock")
        .0
        .and_then(|demand| demand.rate(atria_core::definition::PropertyId::new("Clock", now)));
    assert_eq!(rate, Some(Duration::from_secs(1)));
    rig.pump_until("a tick", |_| number(&window, "now") > first);
}

#[test]
fn a_request_of_the_ui_thread_runs_on_its_platform_and_answers_the_service() {
    use std::ops::ControlFlow;

    use atria_core::ui::{LockScreen, LockState, Platform, Presented};

    struct Fake;

    impl Platform for Fake {
        fn lock_supported(&self) -> bool {
            true
        }
        fn lock_session(&self) -> Result<(), String> {
            Err("no lock window".into())
        }
        fn unlock_session(&self) {}
        fn watch_lock(&self, mut report: Box<dyn FnMut(LockState) -> ControlFlow<()> + Send>) {
            let _flow = report(LockState::Unlocked);
        }
        fn set_lock_window_kind(&self, _present: bool) {}
        fn request(&self, _line: &str) -> Result<(), String> {
            Ok(())
        }
        fn watch_lock_screen(&self, _report: Box<dyn FnMut(LockScreen) -> ControlFlow<()> + Send>) {
        }
        fn watch_lock_activity(&self, _report: Box<dyn FnMut() -> ControlFlow<()> + Send>) {}
        fn watchdog_while_locked(&self) {}
        fn after_presented(&self, _global: &'static str, done: Box<dyn FnOnce(Presented) + Send>) {
            done(Presented::NotShown);
        }
        fn quit(&self) {}
        fn runtime_dir(&self) -> Option<std::path::PathBuf> {
            None
        }
    }

    let mut rig = Rig::new();
    let ui = crate::ui::capability(&rig.commands);
    let (answered, mut answer) = tokio::sync::oneshot::channel();
    let runtime = rig.thread.as_ref().unwrap().runtime().clone();
    // what a service's spawned call does, on the services thread
    runtime.spawn(async move {
        let locked = ui.ask(|platform| platform.lock_session()).await;
        let _gone = answered.send(locked);
    });
    let queue = &mut rig.queue;
    let request = rig
        .timers
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), queue.recv()).await });
    let Ok(Some(Command::Ui(job))) = request else {
        panic!("no request reached the UI thread");
    };
    job(&Fake);
    let answer = rig
        .timers
        .block_on(async { tokio::time::timeout(Duration::from_secs(5), &mut answer).await })
        .unwrap()
        .unwrap();
    assert_eq!(answer, Some(Err("no lock window".to_owned())));
}

const PRESENTING: &str = r#"
    import { LayerWindow, Logic } from "@atria/lib.slint";
    import { Sample, SampleServer } from "@atria/sample.slint";
    export component Agent inherits Logic { SampleServer {} }
    export component Dialog inherits LayerWindow {
        out property <int> loud: Sample.loud.length;
    }
"#;

#[test]
fn a_presentation_is_awaited_in_the_shown_windows_and_never_in_a_logic() {
    let rig = Rig::new();
    let kinds = rig.load(PRESENTING);
    let agent = build(&kinds, "Agent");
    let dialog = build(&kinds, "Dialog");
    agent.set_shown(true);
    dialog.set_shown(true);
    let windows = [&agent as &dyn atria_framework::ShellWindow, &dialog];
    let waited: Vec<&slint::Window> =
        crate::ui::presenting(windows.into_iter(), |window| window.shows("Sample"))
            .into_iter()
            .map(atria_framework::ShellWindow::window)
            .collect();
    assert_eq!(waited.len(), 1, "the dialog alone");
    assert!(std::ptr::eq(waited[0], dialog.window()));
    let alone = [&agent as &dyn atria_framework::ShellWindow];
    assert!(
        crate::ui::presenting(alone.into_iter(), |window| window.shows("Sample")).is_empty(),
        "nothing to wait for: not shown"
    );
}

const ANSWERS: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Asks inherits LayerWindow {
        out property <float> total: Sample.load-every(1s).total;
    }
    export component Reads inherits LayerWindow {
        out property <float> total: Sample.load.total;
    }
"#;

#[test]
fn an_answer_is_awaited_in_the_windows_that_ask_and_not_in_those_that_read() {
    let rig = Rig::new();
    let kinds = rig.load(ANSWERS);
    let asks = build(&kinds, "Asks");
    let reads = build(&kinds, "Reads");
    for window in [&asks, &reads] {
        window.set_shown(true);
        number(window, "total");
        frame(window);
    }
    let windows = [&asks as &dyn atria_framework::ShellWindow, &reads];
    let waited: Vec<&slint::Window> =
        crate::ui::presenting(windows.into_iter(), |window| window.counts_calls("Sample"))
            .into_iter()
            .map(atria_framework::ShellWindow::window)
            .collect();
    assert_eq!(waited.len(), 1, "the asking window alone");
    assert!(std::ptr::eq(waited[0], asks.window()));
}

const POWER: &str = r#"
    import { Logic } from "@atria/lib.slint";
    import { Power, PowerBatteryAlert } from "@atria/power.slint";
    export component Watch inherits Logic {
        out property <float> low: -1;
        out property <bool> available: Power.available;
        callback power-battery-low(level: float);
        power-battery-low(level) => { root.low = level; }
        PowerBatteryAlert { levels: [0.2, 0.1]; }
    }
"#;

#[test]
fn power_hears_the_alert_placed_and_its_event_reaches_the_handler() {
    let mut rig = Rig::new();
    let window = rig.load(POWER)[0].build().unwrap();
    window.set_shown(true);
    walk(&window);
    let levels = rig
        .services
        .sent("power")
        .0
        .and_then(|demand| demand.placed::<atria_power::PowerBatteryAlert>().cloned())
        .map(|alert| alert.levels);
    assert_eq!(levels, Some(vec![0.2, 0.1]));
    rig.pump_until("unavailable", |_| {
        !flag(&window, "available")
            && window
                .instance()
                .get_global_property("Power", "availability")
                .is_ok_and(|reason| {
                    reason
                        != Value::EnumerationValue("ServiceAvailability".into(), "available".into())
                })
    });
    let definition = atria_power::Power::definition();
    let (declared, values) = definition
        .event(&atria_power::BatteryLow { level: 0.2 })
        .unwrap();
    let arguments: Vec<Value> = values
        .iter()
        .map(|value| super::convert::to_slint(value, None))
        .collect();
    window
        .deliver(&declared.callback, &arguments)
        .unwrap()
        .unwrap();
    assert!((number(&window, "low") - 0.2).abs() < 1e-9);
}

const AGENT: &str = r#"
    import { Logic } from "@atria/lib.slint";
    import { NetworkSecretAgent } from "@atria/network.slint";
    export global State { in-out property <bool> on: true; }
    export component Agent inherits Logic {
        if State.on: NetworkSecretAgent {}
    }
"#;

#[test]
fn the_networks_agent_is_placed_by_its_element_alone() {
    let rig = Rig::new();
    let window = rig.load(AGENT)[0].build().unwrap();
    assert!(
        rig.services.running("network"),
        "the element starts its global"
    );
    window.set_shown(true);
    walk(&window);
    let placed = |rig: &Rig| {
        rig.services.sent("network").0.is_some_and(|demand| {
            demand
                .placed::<atria_network::NetworkSecretAgent>()
                .is_some()
        })
    };
    assert!(placed(&rig));
    set_state(&window, false);
    walk(&window);
    assert!(!placed(&rig));
}

#[test]
fn every_registered_view_sets_through_the_link_and_reads_back_equal() {
    use i_slint_compiler::{langtype::Type, native_class::PropertyVisibility};

    let rig = Rig::new();
    let mut checked = 0;
    for definition in rig.services.registry().definitions() {
        for global in &definition.globals {
            let source = format!(
                "import {{ LayerWindow }} from \"@atria/lib.slint\";\nimport {{ {} }} from \"@atria/{}\";\nexport component Shown inherits LayerWindow {{}}\n",
                global.name,
                global.file()
            );
            let instance = rig
                .compile(&source)
                .into_iter()
                .find(|window| window.name() == "Shown")
                .unwrap()
                .create()
                .unwrap();
            rig.services.0.linked.attach(global.name, &instance);
            rig.services.show(global, &super::idle(), false);
            // the checked write refuses a value of a shape the declaration doesn't have, which
            // the unchecked write through the link lets in
            for (name, (ty, visibility)) in instance
                .definition()
                .global_properties_and_callbacks(global.name)
                .unwrap()
            {
                if matches!(ty, Type::Callback(_) | Type::Function(_))
                    || !matches!(
                        visibility,
                        PropertyVisibility::Input | PropertyVisibility::InOut
                    )
                {
                    continue;
                }
                let held = instance.get_global_property(global.name, &name).unwrap();
                instance
                    .set_global_property(global.name, &name, held.clone())
                    .unwrap_or_else(|error| panic!("{}.{name}: {error}", global.name));
                let back = instance.get_global_property(global.name, &name).unwrap();
                assert!(
                    crate::bridge::same(&held, &back),
                    "{}.{name}: {held:?} became {back:?}",
                    global.name
                );
            }
            checked += 1;
        }
    }
    assert!(checked >= 5, "{checked} globals");
}

const EVENT_ONLY: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { SampleLevel } from "@atria/sample.slint";
    export component Osd inherits LayerWindow {
        out property <string> heard;
        callback sample-level-changed(id: string, level: SampleLevel);
        sample-level-changed(id, level) => { root.heard = id; }
    }
"#;

#[test]
fn a_global_referenced_only_by_an_event_runs_and_isnt_connected() {
    let rig = Rig::new();
    let windows = rig.compile(EVENT_ONLY);
    let references = rig.services.references(&windows[0]);
    assert!(references.all.contains("Sample"), "{references:?}");
    assert!(references.connects.is_empty(), "nothing to connect");
    let window = rig.load(EVENT_ONLY)[0].build().unwrap();
    assert!(rig.services.running("sample"));
    let arguments = [
        Value::String("a".into()),
        Value::EnumerationValue("SampleLevel".into(), "loud".into()),
    ];
    window
        .deliver("sample-level-changed", &arguments)
        .unwrap()
        .unwrap();
    assert_eq!(
        window.instance().get_property("heard"),
        Ok(Value::String("a".into()))
    );
}

const WHY: &str = r#"
    import { LayerWindow, Logic } from "@atria/lib.slint";
    import { Sample, SampleHold, SampleServer } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        out property <float> total: Sample.loud.length + Sample.load-every(500ms).total
            + Sample.lookup("a").length;
        SampleHold { linger: 2s; }
    }
    export component Agents inherits Logic { SampleServer {} }
    export component Hidden inherits LayerWindow {
        starts-hidden: true;
        Text { text: Sample.level-name(Sample.level); }
    }
    export component Other inherits LayerWindow { }
"#;

#[test]
fn why_names_the_definitions_that_reference_a_global_and_what_each_counting_window_does() {
    let mut rig = Rig::new();
    let kinds = rig.load(WHY);
    let shown = build(&kinds, "Shown");
    shown.set_shown(true);
    number(&shown, "total");
    frame(&shown);
    let agents = build(&kinds, "Agents");
    agents.set_shown(true);
    walk(&agents);
    let hidden = build(&kinds, "Hidden");
    let running_work = |rig: &Rig| {
        let windows: [(String, &[Rc<super::Use>]); 0] = [];
        rig.services
            .why("Sample", &windows)
            .unwrap()
            .work
            .iter()
            .any(|work| work.item.starts_with("server") && work.state == "running")
    };
    rig.pump_until("the server runs", running_work);
    let windows = [
        ("bar@eDP-1".to_owned(), shown.uses()),
        ("agents".to_owned(), agents.uses()),
        ("hidden".to_owned(), hidden.uses()),
    ];
    let why = rig.services.why("Sample", &windows).unwrap();
    assert_eq!((why.service.as_str(), why.running), ("sample", true));
    assert_eq!(why.reason, "runs: a loaded window references it");
    assert_eq!(why.referenced_by, ["Agents", "Hidden", "Shown"]);
    let [bar, logic] = why.windows.as_slice() else {
        panic!(
            "only the counting windows that do something: {:?}",
            why.windows
        );
    };
    assert_eq!(bar.window, "bar@eDP-1");
    assert_eq!(bar.reads, ["loud"]);
    assert_eq!(bar.asks, ["load-every(500ms)", "lookup(\"a\")"]);
    assert_eq!(bar.places.len(), 1);
    assert!(
        bar.places[0].starts_with("SampleHold { linger: 2000ms"),
        "{:?}",
        bar.places
    );
    assert_eq!(
        (logic.window.as_str(), logic.places.as_slice()),
        ("agents", &["SampleServer".to_owned()][..])
    );
    let items: Vec<&str> = why.work.iter().map(|work| work.item.as_str()).collect();
    for item in ["load", "hold", "server", "lookup"] {
        assert!(
            items.iter().any(|known| known.starts_with(item)),
            "{items:?}"
        );
    }
}

#[test]
fn why_of_a_global_nothing_references_says_so_and_a_misspelt_one_gets_the_nearest() {
    let rig = Rig::new();
    let kinds = rig.load(WHY);
    let _other = build(&kinds, "Other");
    let why = rig.services.why("Clock", &[]).unwrap();
    assert!(!why.running);
    assert_eq!(why.reason, "doesn't run: no loaded window references it");
    assert!(why.referenced_by.is_empty() && why.work.is_empty());
    let refusal = rig.services.why("Sampel", &[]).unwrap_err();
    assert_eq!(refusal.code, atria_ipc::ErrorCode::NotFound);
    assert_eq!(refusal.hints, ["did you mean `Sample`?"]);
}

#[test]
fn the_status_counts_updates_and_a_failure_with_its_error() {
    let mut rig = Rig::new();
    let kinds = rig.load(
        r#"
        import { LayerWindow } from "@atria/lib.slint";
        import { Network } from "@atria/network.slint";
        import { Sample } from "@atria/sample.slint";
        export component Shown inherits LayerWindow {
            Text { text: Sample.level-name(Sample.level) + (Network.available ? "" : "x"); }
        }
    "#,
    );
    let _window = build(&kinds, "Shown");
    let row = |rig: &Rig, global: &str| {
        rig.services
            .status()
            .into_iter()
            .find(|service| service.global == global)
    };
    rig.pump_until("the sample available and the network failed", |rig| {
        row(rig, "Sample").is_some_and(|sample| sample.available == Some(true))
            && row(rig, "Network").is_some_and(|network| network.restarts > 0)
    });
    let sample = row(&rig, "Sample").unwrap();
    assert!(sample.running && sample.wanted && sample.snapshots > 0);
    assert_eq!((sample.restarts, sample.last_error.as_str()), (0, ""));
    let network = row(&rig, "Network").unwrap();
    assert_eq!(network.available, Some(false));
    assert!(!network.last_error.is_empty() && !network.waiting_for.is_empty());
    assert!(network.since_ms_ago.is_some());
    assert!(
        row(&rig, "Clock").is_none(),
        "a service that neither runs nor is wanted has no row"
    );
}

const PANEL: &str = r#"
    import { LayerWindow, Logic } from "@atria/lib.slint";
    import { SampleServer } from "@atria/sample.slint";
    export global State { in-out property <bool> on; }
    export component Panel inherits LayerWindow {
        out property <bool> on: State.on;
    }
    export component Agent inherits Logic {
        if State.on: SampleServer {}
    }
"#;

fn visible(window: &Window) -> bool {
    window.instance().get_global_property("Surface", "visible") == Ok(Value::Bool(true))
}

#[test]
fn a_window_shown_again_while_it_stays_mapped_asks_for_the_frame_it_waits_for() {
    let rig = Rig::new();
    let panel = build(&rig.load(PANEL), "Panel");
    let frames = Frames::connect(&panel);
    panel.set_shown(true);
    frames.draw();
    assert!(visible(&panel));
    let asked = frames.asked.get();
    // a lock counts it hidden and leaves it mapped; the unlock shows it again
    panel.set_shown(false);
    panel.set_shown(true);
    assert_eq!(frames.asked.get(), asked + 1, "a frame is asked for");
    assert!(!visible(&panel), "until the frame");
    frames.draw();
    assert!(visible(&panel));
}

#[test]
fn a_frame_of_any_window_queues_one_walk_of_the_logic_windows() {
    let mut rig = Rig::new();
    let walks = |rig: &mut Rig| {
        std::iter::from_fn(|| rig.queue.try_recv().ok())
            .filter(|command| matches!(command, Command::Walk))
            .count()
    };
    let kinds = rig.load(PANEL);
    let _agent = build(&kinds, "Agent");
    let panel = build(&kinds, "Panel");
    let frames = Frames::connect(&panel);
    panel.set_shown(true);
    walks(&mut rig);
    frames.draw();
    frames.draw();
    assert_eq!(walks(&mut rig), 1, "one walk for the frames before it runs");
    rig.services.walking();
    frames.draw();
    assert_eq!(walks(&mut rig), 1, "and one after");

    let reads = build(&rig.load(RATES), "Reads");
    let frames = Frames::connect(&reads);
    reads.set_shown(true);
    frames.draw();
    assert_eq!(walks(&mut rig), 0, "a config without a Logic walks nothing");
}

#[test]
fn a_reload_during_a_freeze_holds_the_demand_until_its_own_windows_drew() {
    let mut rig = Rig::new();
    let window = rig.load(SERVER)[0].build().unwrap();
    window.set_shown(true);
    walk(&window);
    rig.pump_until("serve", |rig| rig.calls("serve") == 1);
    let before = rig.changes();
    // a second save before the first reload's windows drew
    let _first_kinds = rig.load(SERVER_AGAIN);
    let first = rig.services.freeze();
    drop(window);
    let kinds = rig.load(SERVER);
    let second = rig.services.freeze();
    rig.services.settle_lifetime();
    rig.services.thaw(first);
    assert_eq!(
        rig.changes(),
        before,
        "the first reload's thaw ends nothing"
    );
    let window = kinds[0].build().unwrap();
    window.set_shown(true);
    walk(&window);
    rig.services.thaw(second);
    assert_eq!(rig.changes(), before, "the service heard nothing");
    assert!(rig.heard().0);
}

const LAUNCH: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Launcher inherits LayerWindow {
        public function open(id: string) { Sample.open(id); }
        public function rescan() { Sample.rescan(); }
    }
"#;

#[test]
fn an_action_sent_after_one_that_activates_waits_for_its_token() {
    let mut rig = Rig::new();
    let later = Rc::new(Later::default());
    rig.services
        .set_activation(Rc::clone(&later) as Rc<dyn Activation>);
    let launcher = build(&rig.load(LAUNCH), "Launcher");
    rig.pump_until("the sample available", Rig::sample_available);
    let invoke = |function: &str, arguments: &[Value]| {
        launcher.instance().invoke(function, arguments).unwrap();
    };
    invoke("open", &[Value::String("b".into())]);
    invoke("rescan", &[]);
    rig.pump_for(Duration::from_millis(200));
    assert_eq!(rig.calls("rescan"), 0, "behind the open");
    let token = later.0.borrow_mut().pop().unwrap();
    token(Some("token".into()));
    rig.pump_until("the rescan", |rig| rig.calls("rescan") == 1);
    assert_eq!(
        rig.backend.opened(),
        [("b".to_owned(), Some("token".to_owned()))],
        "the open went first"
    );
    // a token that never comes lets the actions behind it go
    invoke("open", &[Value::String("c".into())]);
    invoke("rescan", &[]);
    let token = later.0.borrow_mut().pop();
    drop(token);
    rig.pump_until("the second rescan", |rig| rig.calls("rescan") == 2);
    assert_eq!(rig.backend.opened().last(), Some(&("c".to_owned(), None)));
}

const MARKER: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Marker inherits LayerWindow {
        out property <color> ink: Sample.ink;
        out property <MouseCursor> cursor: Sample.cursor;
        public function mark(keys: KeyboardModifiers) {
            Sample.mark(PointerEventKind.down, PointerEventButton.back, keys, #ff333380, MouseCursor.not-allowed);
        }
    }
"#;

#[test]
fn slints_builtin_types_cross_to_a_service_and_back() {
    let mut rig = Rig::new();
    let window = build(&rig.load(MARKER), "Marker");
    rig.pump_until("the sample available", Rig::sample_available);
    let keys = Value::Struct(
        [
            ("alt", true),
            ("control", false),
            ("shift", false),
            ("meta", true),
        ]
        .into_iter()
        .map(|(name, held)| (name.to_owned(), Value::Bool(held)))
        .collect(),
    );
    window.instance().invoke("mark", &[keys]).unwrap();
    rig.pump_until("the mark", |rig| !rig.backend.marked().is_empty());
    let mark = rig.backend.marked()[0];
    assert_eq!(mark.kind, atria_core::definition::PointerEventKind::Down);
    assert_eq!(
        mark.button,
        atria_core::definition::PointerEventButton::Back
    );
    assert!(mark.modifiers.alt && mark.modifiers.meta);
    assert!(!mark.modifiers.control && !mark.modifiers.shift);
    assert_eq!(
        (mark.ink.red, mark.ink.green, mark.ink.blue, mark.ink.alpha),
        (0xff, 0x33, 0x33, 0x80)
    );
    assert_eq!(mark.cursor, atria_core::definition::MouseCursor::NotAllowed);
    rig.pump_until("the shown colour and cursor", |_| {
        frame(&window);
        matches!(
            window.instance().get_property("ink"),
            Ok(Value::Brush(slint::Brush::SolidColor(color))) if color.alpha() == 0x80
        )
    });
    assert_matches!(
        window.instance().get_property("ink"),
        Ok(Value::Brush(slint::Brush::SolidColor(color)))
            if (color.red(), color.green(), color.blue()) == (0xff, 0x33, 0x33)
    );
    assert_matches!(
        window.instance().get_property("cursor"),
        Ok(Value::MouseCursorInner(
            i_slint_core::cursor::MouseCursorInner::BuiltIn(
                i_slint_core::items::BuiltInMouseCursor::NotAllowed
            )
        ))
    );
}

const POKER: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Poker inherits LayerWindow {
        anchors: { right: true, bottom: true };
        margins: { right: 10px, bottom: 20px };
        public function poke(x: length, y: length) { Sample.poke(x, y); }
    }
"#;

const WALKER: &str = r#"
    import { NormalWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Walker inherits NormalWindow {
        public function poke(x: length, y: length) { Sample.poke(x, y); }
    }
"#;

/// The point a window at scale 2, 200 by 100 logical pixels, on the second of two outputs side by
/// side (1920 by 1080, the second 40 lower) pokes at 5, 6, as the service gets it.
fn poked_from(source: &str, component: &str) -> (f64, f64) {
    let mut rig = Rig::new();
    let window = build(&rig.load(source), component);
    rig.pump_until("the sample available", Rig::sample_available);
    window
        .instance()
        .window()
        .dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    window
        .instance()
        .window()
        .set_size(slint::PhysicalSize::new(400, 200));
    for (property, pixels) in [
        ("x", 1920.0),
        ("y", 40.0),
        ("width", 1920.0),
        ("height", 1080.0),
    ] {
        window
            .instance()
            .set_global_property("Screen", property, Value::Number(pixels))
            .unwrap();
    }
    window
        .instance()
        .invoke("poke", &[Value::Number(5.0), Value::Number(6.0)])
        .unwrap();
    rig.pump_until("the poke", |rig| !rig.backend.poked().is_empty());
    rig.backend.poked()[0]
}

#[test]
fn a_layer_windows_point_reaches_the_service_as_a_point_of_the_layout() {
    // its top left: the output's right edge less the margin and the width, the bottom less the
    // margin and the height, in logical pixels whatever the scale
    assert_eq!(
        poked_from(POKER, "Poker"),
        (1920.0 + 1710.0 + 5.0, 40.0 + 960.0 + 6.0)
    );
}

#[test]
fn another_windows_point_is_counted_from_the_top_left_of_its_output() {
    assert_eq!(poked_from(WALKER, "Walker"), (1920.0 + 5.0, 40.0 + 6.0));
}

const STARTING: &str = r#"
    import { AttemptStatus, LayerWindow, ServiceAvailability } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        out property <bool> available: Sample.available;
        out property <ServiceAvailability> availability: Sample.availability;
        out property <bool> pending: Sample.lookup-attempt("Be").status != AttemptStatus.done;
    }
"#;

/// The variant of the window's enum property `property`.
fn variant(window: &Window, property: &str) -> String {
    match window.instance().get_property(property) {
        Ok(Value::EnumerationValue(_, variant)) => variant,
        other => panic!("{property}: {other:?}"),
    }
}

#[test]
fn a_window_made_while_its_service_stops_shows_it_starting() {
    let mut rig = Rig::new();
    let window = rig.load(STARTING)[0].build().unwrap();
    window.set_shown(true);
    flag(&window, "pending");
    frame(&window);
    rig.pump_until("available and answered", |_| {
        flag(&window, "available") && !flag(&window, "pending")
    });
    assert_eq!(variant(&window, "availability"), "available");
    let window = reload(&rig, window, NEITHER, true);
    // referenced again before its stop has ended
    let window = reload(&rig, window, STARTING, true);
    assert!(!rig.services.running("sample"), "the start waits");
    assert!(!flag(&window, "available"), "not the stopped run's");
    assert_eq!(variant(&window, "availability"), "starting");
    assert!(flag(&window, "pending"), "its query waits for the next run");
    rig.pump_until("the next run", |_| flag(&window, "available"));
    assert_eq!(variant(&window, "availability"), "available");
}

const TALLY: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleLevel } from "@atria/sample.slint";
    import { Tally } from "@atria/tally.slint";
    export component Counted inherits LayerWindow {
        out property <int> loud: Tally.loud-count("");
        public function set(id: string, level: SampleLevel) { Sample.set-level(id, level); }
    }
"#;

#[test]
fn a_global_with_no_property_is_shown_the_state_to_the_function_over_it() {
    let mut rig = Rig::new();
    let window = rig.load(TALLY)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    assert_eq!(number(&window, "loud"), 0.0);
    window
        .instance()
        .invoke(
            "set",
            &[
                Value::String("a".into()),
                Value::EnumerationValue("SampleLevel".into(), "loud".into()),
            ],
        )
        .unwrap();
    rig.pump_until("the loud item", |_| number(&window, "loud") > 0.5);
}

const REPEATED_QUERY: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleLevel } from "@atria/sample.slint";
    export component Repeated inherits LayerWindow {
        in-out property <int> made;
        VerticalLayout {
            for item in Sample.lookup(""): Text {
                init => { root.made += 1; }
                text: item.level == SampleLevel.loud ? "loud" : "quiet";
            }
        }
        public function set(id: string, level: SampleLevel) { Sample.set-level(id, level); }
    }
"#;

fn texts(window: &Window) -> Vec<String> {
    i_slint_backend_testing::ElementHandle::find_by_element_type_name(window.instance(), "Text")
        .filter_map(|text| text.accessible_label())
        .map(|label| label.to_string())
        .collect()
}

#[test]
fn a_for_over_a_query_survives_a_row_changed_in_place() {
    let mut rig = Rig::new();
    let window = rig.load(REPEATED_QUERY)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    rig.pump_until("the items", |_| {
        frame(&window);
        texts(&window).len() == 2
    });
    window
        .instance()
        .invoke(
            "set",
            &[
                Value::String("a".into()),
                Value::EnumerationValue("SampleLevel".into(), "loud".into()),
            ],
        )
        .unwrap();
    rig.pump_until("the changed row", |_| {
        frame(&window);
        texts(&window) == ["loud", "quiet"]
    });
    // the changed row's item is kept, not made again
    assert_eq!(number(&window, "made"), 2.0);
}

const NARROWED: &str = r#"
    import { LayerWindow, ServiceAvailability } from "@atria/lib.slint";
    import { Sample, SampleLevel } from "@atria/sample.slint";
    export component Narrowed inherits LayerWindow {
        out property <bool> available: Sample.available;
        out property <ServiceAvailability> availability: Sample.availability;
        out property <int> items: Sample.items.length;
        public function set(id: string, level: SampleLevel) { Sample.set-level(id, level); }
    }
"#;

#[test]
fn a_view_that_says_it_cant_work_narrows_its_globals_availability() {
    let mut rig = Rig::new();
    let window = rig.load(NARROWED)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    rig.pump_until("available with items", |_| {
        flag(&window, "available") && number(&window, "items") > 0.0
    });
    let invoke = |level: &str| {
        window
            .instance()
            .invoke(
                "set",
                &[
                    Value::String("a".into()),
                    Value::EnumerationValue("SampleLevel".into(), level.into()),
                ],
            )
            .unwrap();
    };
    invoke("power-off");
    rig.pump_until("narrowed", |_| !flag(&window, "available"));
    assert_eq!(variant(&window, "availability"), "not-supported");
    assert_eq!(number(&window, "items"), 0.0, "the view's default shows");
    let status = rig.services.status();
    let sample = status.iter().find(|row| row.global == "Sample").unwrap();
    assert_eq!(sample.available, Some(false));
    assert_eq!(sample.unavailable_reason, "not supported");
    invoke("quiet");
    rig.pump_until("widened", |_| flag(&window, "available"));
    assert_eq!(variant(&window, "availability"), "available");
    assert!(number(&window, "items") > 0.0);
}

/// How often the bindings of `Sample`'s functions over the state were told to run again.
fn states_shown(rig: &Rig) -> Option<u32> {
    rig.services
        .0
        .shared
        .borrow()
        .get("Sample")
        .map(|shared| shared.shown.as_ref().get_untracked())
}

#[test]
fn a_function_over_the_state_runs_again_only_for_another_state() {
    let mut rig = Rig::new();
    let window = rig.load(SEARCH)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    rig.pump_until("the first state", |_| number(&window, "found") > 0.5);
    let before = states_shown(&rig);
    let sample = rig.services.0.registry.index("sample").unwrap();
    // what an event or new answers do: the same state shown again
    rig.services.apply(sample);
    assert_eq!(states_shown(&rig), before);
    window
        .instance()
        .invoke("make-loud", &[Value::String("b".into())])
        .unwrap();
    rig.pump_until("the next state", |_| flag(&window, "loud"));
    assert_ne!(states_shown(&rig), before);
}

const SEARCHING: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        in property <bool> on: true;
        out property <int> found: root.on ? Sample.search("Be").length : 0;
    }
"#;

#[test]
fn a_window_that_only_calls_a_function_reads_what_it_declares_until_it_stops() {
    let rig = Rig::new();
    let window = rig.load(SEARCHING)[0].build().unwrap();
    window.set_shown(true);
    number(&window, "found");
    frame(&window);
    let reads_items = |rig: &Rig| {
        rig.services
            .sent("sample")
            .0
            .is_some_and(|demand| demand.reads(SampleView::ITEMS))
    };
    assert!(reads_items(&rig), "the call keeps `items` followed");
    window
        .instance()
        .set_property("on", Value::Bool(false))
        .unwrap();
    number(&window, "found");
    frame(&window);
    assert!(
        !reads_items(&rig),
        "a window that stops calling drops the read"
    );
}

const MAGNIFIED: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        out property <string> name: Sample.magnified("a");
    }
"#;

#[test]
fn an_ask_takes_the_scale_of_the_window_that_asks() {
    use slint::ComponentHandle as _;
    use slint::platform::WindowEvent;

    let rig = Rig::new();
    let kinds = rig.load(MAGNIFIED);
    let scales = |rig: &Rig| {
        let mut scales: Vec<f32> = rig
            .services
            .sent("sample")
            .0
            .unwrap_or_default()
            .queries::<Magnified>()
            .map(|ask| ask.window_scale)
            .collect();
        scales.sort_by(f32::total_cmp);
        scales
    };
    let windows: Vec<Window> = [1.0, 2.0]
        .into_iter()
        .map(|scale_factor| {
            let window = build(&kinds, "Shown");
            window
                .instance()
                .window()
                .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
            window.set_shown(true);
            window.instance().get_property("name").unwrap();
            frame(&window);
            window
        })
        .collect();
    assert_eq!(scales(&rig), [1.0, 2.0], "one ask per scale");
    // a window moved to another output asks again at its new scale
    windows[0]
        .instance()
        .window()
        .dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 3.0 });
    windows[0].instance().get_property("name").unwrap();
    frame(&windows[0]);
    assert_eq!(scales(&rig), [2.0, 3.0]);
}

const READER: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Reader inherits LayerWindow {
        starts-hidden: true;
        public function total() -> float { return Sample.load.total; }
    }
"#;

#[test]
fn a_hold_counts_a_hidden_windows_reads_until_it_is_released() {
    let rig = Rig::new();
    let reader = build(&rig.load(READER), "Reader");
    assert_eq!(rig.heard().2, None, "a hidden window counts nothing");
    let mut hold = rig.services.hold(reader.uses(), Held::All);
    assert_eq!(
        rig.heard().2,
        Some(Duration::from_secs(2)),
        "the read no binding made, at the plain read's rate"
    );
    assert_eq!(
        hold.waits.len(),
        1,
        "the service's demand changed: it delivers"
    );
    let waits = std::mem::take(&mut hold.waits);
    rig.timers.block_on(async {
        for (_, _, wait) in waits {
            tokio::time::timeout(Duration::from_secs(5), wait)
                .await
                .expect("the service settled");
        }
    });
    rig.services.release(hold);
    assert_eq!(rig.heard().2, None, "the last release withdraws it");
}

#[test]
fn a_second_hold_on_a_service_that_hears_the_same_demand_waits_for_nothing() {
    let rig = Rig::new();
    let reader = build(&rig.load(READER), "Reader");
    let first = rig.services.hold(reader.uses(), Held::All);
    let second = rig.services.hold(reader.uses(), Held::All);
    assert!(second.waits.is_empty(), "its work runs already");
    rig.services.release(first);
    assert_eq!(
        rig.heard().2,
        Some(Duration::from_secs(2)),
        "the second still holds"
    );
    rig.services.release(second);
    assert_eq!(rig.heard().2, None);
}

#[test]
fn the_bound_of_a_hold_runs_on_the_ui_threads_timer_not_on_tokio() {
    testing_backend();
    assert!(
        tokio::runtime::Handle::try_current().is_err(),
        "this thread has no tokio runtime"
    );
    let mut bound = std::pin::pin!(After::new(Duration::from_millis(200)));
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(bound.as_mut().poll(&mut cx).is_pending());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(150));
    i_slint_core::platform::update_timers_and_animations();
    assert!(bound.as_mut().poll(&mut cx).is_pending(), "not yet");
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(60));
    i_slint_core::platform::update_timers_and_animations();
    assert!(bound.as_mut().poll(&mut cx).is_ready(), "the timer fired");
}

const ATTEMPTS: &str = r#"
    import { AttemptStatus, LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleAttempt, SampleLevel } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        in property <string> id: "a";
        in property <bool> watching: true;
        out property <SampleAttempt> attempt: Sample.set-level-attempt(root.id);
        out property <int> status: root.attempt.status == AttemptStatus.busy ? 1
            : root.attempt.status == AttemptStatus.done ? 2
            : root.attempt.status == AttemptStatus.failed ? 3
            : root.attempt.status == AttemptStatus.waiting ? 4 : 0;
        public function loud(id: string) { Sample.set-level(id, SampleLevel.loud); }
        public function loud-and-read(id: string) -> int {
            Sample.set-level(id, SampleLevel.loud);
            return Sample.set-level-attempt(id).status == AttemptStatus.busy ? 1 : 0;
        }
    }
"#;

const FEEDING: &str = r#"
    import { AttemptStatus, LayerWindow } from "@atria/lib.slint";
    import { Sample } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        out property <int> status: Sample.set-level-attempt("a").status == AttemptStatus.busy ? 1
            : Sample.set-level-attempt("a").status == AttemptStatus.done ? 2 : 0;
        out property <string> log;
        changed status => { root.log += root.status + ","; }
        public function louden(id: string) { Sample.louden(id); }
    }
"#;

const UNWATCHED: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleLevel } from "@atria/sample.slint";
    export component Shown inherits LayerWindow {
        public function loud(id: string) { Sample.set-level(id, SampleLevel.loud); }
    }
"#;

#[expect(clippy::cast_possible_truncation, reason = "a status is 0 to 4")]
fn status(window: &Window) -> i32 {
    number(window, "status") as i32
}

#[test]
fn an_attempt_asked_before_any_call_is_idle_and_demands_nothing() {
    let rig = Rig::new();
    let window = rig.load(ATTEMPTS)[0].build().unwrap();
    window.set_shown(true);
    let before = rig.changes();
    assert_eq!(status(&window), 0, "idle before any call");
    window
        .instance()
        .set_property("id", Value::String("nobody".into()))
        .unwrap();
    assert_eq!(
        status(&window),
        0,
        "a target that doesn't exist is idle too"
    );
    frame(&window);
    assert_eq!(
        rig.changes(),
        before,
        "an action's attempt is no demand on the service"
    );
    assert_eq!(rig.services.attempts_of("sample").unwrap().len(), 0);
}

#[test]
fn busy_shows_at_the_click_in_every_window_and_done_follows_once() {
    let mut rig = Rig::new();
    rig.backend.hold(true);
    let kinds = rig.load(ATTEMPTS);
    let (first, second) = (build(&kinds, "Shown"), build(&kinds, "Shown"));
    for window in [&first, &second] {
        window.set_shown(true);
        // the binding is read, as drawing does, before the frame settles what it reads
        assert_eq!(status(window), 0);
        frame(window);
    }
    rig.pump_until("available", Rig::sample_available);
    first
        .instance()
        .invoke("loud", &[Value::String("a".into())])
        .unwrap();
    assert_eq!(status(&first), 1, "busy in the window that clicked");
    assert_eq!(status(&second), 1, "busy in the other window");
    rig.pump_for(Duration::from_millis(100));
    assert_eq!(
        (status(&first), status(&second)),
        (1, 1),
        "kept open until it ends"
    );
    rig.services
        .send_internal("Sample", "release", &[])
        .unwrap();
    rig.pump_until("done", |_| status(&first) == 2 && status(&second) == 2);
    assert_eq!(rig.attempt_wakes, 1, "one watched end woke the UI once");
}

fn log(window: &Window) -> String {
    match window.instance().get_property("log") {
        Ok(Value::String(log)) => log.to_string(),
        other => panic!("{other:?}"),
    }
}

/// An action that reports through another's attempt begins it at the call, on the UI thread: a
/// held call is `busy` at once, and its end is a change, whether the service holds the call or
/// answers at once.
#[test]
fn a_feeding_call_begins_at_the_call_and_its_end_is_a_change() {
    for held in [true, false] {
        let mut rig = Rig::new();
        rig.backend.hold(held);
        let window = rig.load(FEEDING)[0].build().unwrap();
        window.set_shown(true);
        assert_eq!(status(&window), 0);
        frame(&window);
        rig.pump_until("available", Rig::sample_available);
        window
            .instance()
            .invoke("louden", &[Value::String("a".into())])
            .unwrap();
        // begun at the call; a service that answers at once may have ended it before this read
        let at_call = status(&window);
        assert!(
            if held { at_call == 1 } else { at_call != 0 },
            "begun at the call, held {held}: {at_call}"
        );
        if held {
            frame(&window);
            assert_eq!(log(&window), "1,", "a change for busy");
            rig.pump_for(Duration::from_millis(100));
            assert_eq!(status(&window), 1, "kept open until it ends");
            rig.services
                .send_internal("Sample", "release", &[])
                .unwrap();
        }
        rig.pump_until("done", |_| status(&window) == 2);
        frame(&window);
        let log = log(&window);
        assert!(
            if held {
                log == "1,2,"
            } else {
                log.ends_with("2,")
            },
            "a change for the end, held {held}: {log}"
        );
    }
}

#[test]
fn a_handler_reads_the_attempt_it_just_began() {
    let mut rig = Rig::new();
    rig.backend.hold(true);
    let window = rig.load(ATTEMPTS)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    rig.pump_until("available", Rig::sample_available);
    let busy = window
        .instance()
        .invoke("loud-and-read", &[Value::String("a".into())])
        .unwrap();
    assert_eq!(busy, Value::Number(1.0));
}

#[test]
fn a_watched_attempt_goes_idle_when_the_window_stops_watching() {
    let mut rig = Rig::new();
    let window = rig.load(ATTEMPTS)[0].build().unwrap();
    window.set_shown(true);
    assert_eq!(status(&window), 0);
    frame(&window);
    rig.pump_until("available", Rig::sample_available);
    window
        .instance()
        .invoke("loud", &[Value::String("a".into())])
        .unwrap();
    rig.pump_until("done", |_| status(&window) == 2);
    window.set_shown(false);
    rig.services
        .recompute_all([rig.services.registry().index("sample").unwrap()]);
    assert_eq!(
        rig.services.attempts_of("sample").unwrap().len(),
        0,
        "nothing is kept for nobody"
    );
}

#[test]
fn a_burst_of_a_thousand_unwatched_calls_wakes_the_ui_zero_times() {
    let mut rig = Rig::new();
    let window = rig.load(UNWATCHED)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    rig.pump_until("available", Rig::sample_available);
    for number in 0..1000 {
        window
            .instance()
            .invoke("loud", &[Value::String(number.to_string().into())])
            .unwrap();
    }
    rig.pump_for(Duration::from_millis(300));
    assert_eq!(rig.attempt_wakes, 0, "nobody watched: nobody woke");
    let held = rig.services.attempts_of("sample").unwrap().len();
    assert!(held <= atria_core::runtime::UNSEEN_CAP, "held {held}");
}

const LISTED: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleItem, SampleLevel } from "@atria/sample.slint";
    import { Tally } from "@atria/tally.slint";
    export component Listed inherits LayerWindow {
        in property <string> prefix: "";
        out property <[SampleItem]> found: Sample.search("");
        out property <[string]> names: Tally.names-from(root.prefix);
        out property <int> total: Tally.names-from("").length + Tally.names-from("").length;
        out property <string> first: Tally.names-from("")[0];
        public function set(id: string, level: SampleLevel) { Sample.set-level(id, level); }
    }
"#;

fn list(window: &Window, property: &str) -> slint::ModelRc<Value> {
    match window.instance().get_property(property) {
        Ok(Value::Model(model)) => model,
        other => panic!("{property}: {other:?}"),
    }
}

#[test]
fn a_functions_list_answer_keeps_its_model_across_states_and_a_function_over_the_state_counts_no_call()
 {
    let mut rig = Rig::new();
    let window = rig.load(LISTED)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    rig.pump_until("the items", |_| list(&window, "found").row_count() == 2);
    let (found, names) = (list(&window, "found"), list(&window, "names"));
    assert_eq!(names.row_count(), 2);
    frame(&window);
    let calls = |window: &Window| -> Vec<&'static str> {
        window
            .uses()
            .iter()
            .flat_map(|usage| usage.counted().1)
            .map(|(callback, _)| callback)
            .collect()
    };
    assert_eq!(
        calls(&window),
        ["search"],
        "a function that reads nothing counts no call"
    );
    let second = found.row_data(1);
    window
        .instance()
        .invoke(
            "set",
            &[
                Value::String("a".into()),
                Value::EnumerationValue("SampleLevel".into(), "loud".into()),
            ],
        )
        .unwrap();
    rig.pump_until("the loud row", |_| {
        list(&window, "found")
            .row_data(0)
            .as_ref()
            .and_then(|row| crate::bridge::field(row, "level").cloned())
            == Some(Value::EnumerationValue("SampleLevel".into(), "loud".into()))
    });
    frame(&window);
    assert!(
        found == list(&window, "found"),
        "a function that reads keeps its model"
    );
    assert!(
        names == list(&window, "names"),
        "a function over the state keeps its model"
    );
    assert_eq!(found.row_data(1), second, "a row that didn't change stays");
    assert_eq!(calls(&window), ["search"]);
    window
        .instance()
        .set_property("prefix", Value::String("B".into()))
        .unwrap();
    let other = list(&window, "names");
    assert!(names != other, "another argument has a model of its own");
    assert_eq!(other.row_count(), 1);
}

const REPEATED: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Sample, SampleLevel } from "@atria/sample.slint";
    export component Repeated inherits LayerWindow {
        VerticalLayout {
            for item in Sample.search(""): Text {
                text: item.level == SampleLevel.loud ? "loud" : "quiet";
            }
        }
        public function set(id: string, level: SampleLevel) { Sample.set-level(id, level); }
    }
"#;

#[test]
fn a_for_over_a_function_keeps_working_when_a_row_changes_in_place() {
    let mut rig = Rig::new();
    let window = rig.load(REPEATED)[0].build().unwrap();
    window.set_shown(true);
    frame(&window);
    rig.pump_until("the items", |_| {
        frame(&window);
        texts(&window).len() == 2
    });
    window
        .instance()
        .invoke(
            "set",
            &[
                Value::String("a".into()),
                Value::EnumerationValue("SampleLevel".into(), "loud".into()),
            ],
        )
        .unwrap();
    rig.pump_until("the changed row", |_| {
        frame(&window);
        texts(&window) == ["loud", "quiet"]
    });
}

const GRID: &str = r#"
    import { LayerWindow } from "@atria/lib.slint";
    import { Clock, ClockDay } from "@atria/clock.slint";
    export component Grid inherits LayerWindow {
        out property <float> now: Clock.now-every(1s);
        out property <[ClockDay]> days: Clock.month-grid(2026, 11, 1);
        VerticalLayout {
            for day in Clock.month-grid(2026, 11, 1): Text {
                text: day.day;
                accessible-label: day.day;
            }
        }
    }
"#;

#[test]
fn a_for_over_the_month_grid_keeps_its_rows_across_a_clock_tick() {
    let mut rig = Rig::new();
    let window = rig.load(GRID)[0].build().unwrap();
    window.set_shown(true);
    let first = number(&window, "now");
    frame(&window);
    let days = list(&window, "days");
    assert_eq!(days.row_count(), 42);
    rig.pump_until("a tick", |_| number(&window, "now") > first);
    frame(&window);
    assert!(days == list(&window, "days"), "the model stays");
    assert_eq!(days.row_count(), 42);
    let shown = texts(&window);
    assert_eq!(shown.len(), 42);
    assert_eq!(shown[..8], ["26", "27", "28", "29", "30", "31", "1", "2"]);
}
