//! Script globals as windows meet them: programs on a real services thread, windows on Slint's
//! testing backend, and the updates applied in batches as the shell applies them.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

use atria_core::Diagnostic;
use atria_framework::ShellWindow as _;
use i_slint_core::properties::ChangeTracker;
use slint::Model as _;
use slint_interpreter::{ComponentDefinition, Value};
use tokio::sync::mpsc::UnboundedReceiver;

use super::declare;
use crate::bridge::{Context, Kind, Window};
use crate::commands::{Command, Commands, superseded};
use crate::config;
use crate::library::Library;
use crate::registry::Registry;
use crate::services::tests::testing_backend;
use crate::services::{Held, Services};

const WAIT: Duration = Duration::from_secs(10);

/// The services with no registered service, on a services thread of their own, and what the
/// programs tell.
struct Rig {
    thread: Option<ServicesThread>,
    services: Services,
    commands: Commands,
    queue: UnboundedReceiver<Command>,
    library: Rc<Library>,
    timers: tokio::runtime::Runtime,
}

impl Rig {
    fn new() -> Self {
        testing_backend();
        let thread = ServicesThread::start().unwrap();
        let (commands, queue) = Commands::new();
        let registry = Rc::new(Registry::default());
        let library = Rc::new(registry.library());
        let services = Services::new(registry, thread.services(), commands.clone());
        Self {
            thread: Some(thread),
            services,
            commands,
            queue,
            library,
            timers: tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap(),
        }
    }

    fn compile(&self, source: &str) -> Vec<ComponentDefinition> {
        config::compile_source(source, &self.library)
            .unwrap_or_else(|errors| panic!("{errors:?}"))
            .windows
    }

    /// Loads `source`: its script globals replace the earlier ones, and its kinds are returned.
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
            config_dir: PathBuf::new(),
        });
        windows
            .into_iter()
            .map(|definition| Kind::new(definition, Rc::clone(&context)))
            .collect()
    }

    /// Applies what is queued, a batch at a time with what a later change in it supersedes
    /// skipped, as the shell does.
    fn apply_queued(&mut self) {
        let mut batch = Vec::new();
        while let Ok(command) = self.queue.try_recv() {
            batch.push(command);
        }
        let skipped = superseded(&batch);
        for (command, skipped) in batch.into_iter().zip(skipped) {
            if let (
                Command::Service {
                    service,
                    run,
                    update,
                },
                false,
            ) = (command, skipped)
            {
                self.services.update(service, run, update);
            }
        }
        ChangeTracker::run_change_handlers();
    }

    /// Applies what the programs tell until `done` holds, at most [`WAIT`].
    fn pump(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.apply_queued();
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.idle(Duration::from_millis(10));
        }
    }

    /// Applies what comes for `time`.
    fn settle(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.apply_queued();
            self.idle(Duration::from_millis(10));
        }
        self.apply_queued();
    }

    fn idle(&self, time: Duration) {
        self.timers
            .block_on(async { tokio::time::sleep(time).await });
    }

    /// The status row of `Weather`.
    fn weather(&self) -> atria_ipc::Service {
        self.services
            .status()
            .into_iter()
            .find(|service| service.global == "Weather")
            .unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        // the bindings stop their programs as they go
        self.services.load(&[]);
        if let Some(thread) = self.thread.take() {
            thread.stop();
        }
    }
}

fn build(kinds: &[Kind], name: &str) -> Window {
    kinds
        .iter()
        .find(|kind| atria_framework::WindowKind::name(*kind) == name)
        .unwrap_or_else(|| panic!("no kind {name}"))
        .build()
        .unwrap()
}

/// What a frame does to a shown window: its bindings evaluate (here, by reading every public
/// property), the change handlers run, and the frame hook settles.
fn frame(window: &Window) {
    let names: Vec<String> = window
        .instance()
        .definition()
        .properties()
        .map(|(name, _)| name)
        .collect();
    for name in names {
        let _value = window.instance().get_property(&name);
    }
    ChangeTracker::run_change_handlers();
    window.settle();
}

/// What the runtime does to a `Logic` after a command.
fn walk(window: &Window) {
    window.instantiate();
    frame(window);
}

fn get(window: &Window, property: &str) -> Value {
    window
        .instance()
        .get_global_property("Weather", property)
        .unwrap()
}

fn set(window: &Window, property: &str, value: Value) {
    window
        .instance()
        .set_global_property("Weather", property, value)
        .unwrap();
    ChangeTracker::run_change_handlers();
}

fn call(window: &Window, callback: &str, args: &[Value]) {
    window
        .instance()
        .invoke_global("Weather", callback, args)
        .unwrap();
}

fn text(value: Value) -> String {
    match value {
        Value::String(text) => text.to_string(),
        other => panic!("not a string: {other:?}"),
    }
}

fn names(value: Value) -> Vec<String> {
    match value {
        Value::Model(rows) => rows.iter().map(text).collect(),
        other => panic!("not a list: {other:?}"),
    }
}

/// The variant `Weather.availability` shows.
fn variant(window: &Window) -> String {
    match get(window, "availability") {
        Value::EnumerationValue(_, variant) => variant,
        other => panic!("not an enum: {other:?}"),
    }
}

fn available(window: &Window) -> bool {
    get(window, "available") == Value::Bool(true)
}

fn lines(file: &Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

fn marker(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    dir.path().join(name)
}

/// `script` as a Slint string literal's contents.
fn escaped(script: &str) -> String {
    script
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// A config whose script global `Weather` runs `script`, a shell command line, with `extra` in
/// the global, and the windows `windows`.
fn config(script: &str, extra: &str, windows: &str) -> String {
    format!(
        r#"
        import {{ LayerWindow, Logic, ServiceAvailability }} from "@atria/lib.slint";
        export struct Detail {{ pending: bool, text: string, degrees: int }}
        export global Weather {{
            in-out property <string> program: "{script}";
            out property <[string]> script: ["sh", "-c", program];
            in property <bool> available;
            in property <ServiceAvailability> availability;
            in property <string> summary;
            in property <float> temperature;
            in property <int> count;
            in property <[string]> names;
            {extra}
            callback refresh();
            callback pick(string, int);
        }}
        {windows}
        "#,
        script = escaped(script)
    )
}

/// A shown window that reads `Weather.summary`.
const READER: &str = r"
    export component Reader inherits LayerWindow {
        starts-hidden: false;
        out property <string> seen: Weather.summary;
    }
";

/// A shown window that references `Weather`, calls it and reads nothing of it.
const IDLE: &str = r"
    export component Idle inherits LayerWindow {
        starts-hidden: false;
        callback go();
        go => { Weather.refresh(); }
    }
";

/// The rate asks of the string and the number the program fills.
const RATES: &str = "pure callback summary-every(duration) -> string;\n pure callback temperature-every(duration) -> float;";

/// A shown window that reads `Weather.summary` and can call `Weather.pick`.
const READ_AND_CALL: &str = r#"
    export component ReadAndCall inherits LayerWindow {
        starts-hidden: false;
        out property <string> seen: Weather.summary;
        callback go();
        go => { Weather.pick("x", 4); }
    }
"#;

/// Writes every line it reads into `file`.
fn recorder(file: &Path) -> String {
    format!(
        "while IFS= read -r line; do echo \"$line\" >> {}; done",
        file.display()
    )
}

#[test]
fn a_read_runs_the_program_whose_lines_fill_properties_by_name_and_type() {
    let mut rig = Rig::new();
    // each step waits for a call, so that every line is seen by itself
    let kinds = rig.load(&config(
        r#"read reads
           echo '{"summary":"rain","temperature":21.5,"count":3,"names":["a","b"]}'
           read step
           echo '{"no-such":1,"count":"three","temperature":null,"names":[1]}'
           read step
           echo '{"summary":"sun","names":["c"]}'
           exec sleep 30"#,
        "",
        READER,
    ));
    let window = build(&kinds, "Reader");
    window.set_shown(true);
    frame(&window);
    rig.pump("the first line", |_| {
        text(get(&window, "summary")) == "rain"
    });
    assert_eq!(get(&window, "temperature"), Value::Number(21.5));
    assert_eq!(get(&window, "count"), Value::Number(3.0));
    assert_eq!(names(get(&window, "names")), ["a", "b"]);

    call(&window, "refresh", &[]);
    rig.settle(Duration::from_millis(300));
    assert_eq!(get(&window, "count"), Value::Number(3.0), "kept");
    assert_eq!(get(&window, "temperature"), Value::Number(21.5), "kept");
    assert_eq!(names(get(&window, "names")), ["a", "b"], "kept");

    call(&window, "refresh", &[]);
    rig.pump("the line after the bad ones", |_| {
        text(get(&window, "summary")) == "sun"
    });
    assert_eq!(names(get(&window, "names")), ["c"]);
}

#[test]
fn only_a_counting_window_that_reads_the_global_runs_its_program() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let started = marker(&dir, "started");
    let kinds = rig.load(&config(
        &format!("echo run >> {}; exec sleep 30", started.display()),
        "",
        &format!(
            "{IDLE}
            export component Panel inherits LayerWindow {{
                starts-hidden: true;
                out property <string> seen: Weather.summary;
            }}"
        ),
    ));
    let blind = build(&kinds, "Idle");
    let panel = build(&kinds, "Panel");
    blind.set_shown(true);
    frame(&blind);
    frame(&panel);
    rig.settle(Duration::from_millis(300));
    assert_eq!(
        lines(&started),
        Vec::<String>::new(),
        "a shown window that doesn't read it and a hidden one that does"
    );

    panel.set_shown(true);
    frame(&panel);
    rig.pump("the program to start", |_| {
        available(&panel) && lines(&started) == ["run"]
    });

    panel.set_shown(false);
    rig.pump("the program to stop", |_| !available(&panel));
    assert_eq!(variant(&panel), "not-running");
    assert_eq!(lines(&started), ["run"]);
}

#[test]
fn a_logic_that_reads_the_global_runs_its_program() {
    let mut rig = Rig::new();
    let kinds = rig.load(&config(
        r#"echo '{"summary":"up"}'; exec sleep 30"#,
        "",
        r"export component Watch inherits Logic {
            out property <string> seen: Weather.summary;
        }",
    ));
    let watch = build(&kinds, "Watch");
    watch.set_shown(true);
    walk(&watch);
    rig.pump("the program", |_| text(get(&watch, "summary")) == "up");
}

#[test]
fn the_programs_own_availability_wins_while_it_runs() {
    let mut rig = Rig::new();
    let kinds = rig.load(&config(
        r#"read reads
           echo '{"summary":"up"}'
           read go
           echo '{"availability":"not-configured"}'
           read go
           echo '{"availability":"available"}'
           exec sleep 30"#,
        "",
        READER,
    ));
    let window = build(&kinds, "Reader");
    let status = |rig: &Rig| {
        let weather = rig.weather();
        (weather.available, weather.unavailable_reason)
    };
    assert!(!available(&window));
    assert_eq!(variant(&window), "not-running");
    assert_eq!(status(&rig), (Some(false), "not running".to_owned()));

    window.set_shown(true);
    frame(&window);
    rig.pump("the program to be available", |_| available(&window));
    assert_eq!(variant(&window), "available");
    assert_eq!(status(&rig), (Some(true), String::new()));

    call(&window, "refresh", &[]);
    rig.pump("the program to say it is down", |_| !available(&window));
    assert_eq!(variant(&window), "not-configured");
    assert_eq!(status(&rig), (Some(false), "not configured".to_owned()));

    call(&window, "refresh", &[]);
    rig.pump("the program to say it is back", |_| available(&window));
}

#[test]
fn a_global_with_only_available_hears_the_program_say_it_is_down() {
    let mut rig = Rig::new();
    let kinds = rig.load(
        &config(
            r#"read reads
               echo '{"summary":"up"}'
               read go
               echo '{"availability":"not-configured"}'
               exec sleep 30"#,
            "",
            READER,
        )
        .replace("in property <ServiceAvailability> availability;", ""),
    );
    let window = build(&kinds, "Reader");
    window.set_shown(true);
    frame(&window);
    rig.pump("the program to be available", |_| available(&window));

    call(&window, "refresh", &[]);
    rig.pump("the program to say it is down", |_| !available(&window));
    assert_eq!(rig.weather().unavailable_reason, "not configured");
}

#[test]
fn a_program_that_isnt_there_is_not_running_and_its_failure_is_in_the_status() {
    let mut rig = Rig::new();
    let kinds = rig.load(
        &config("x", "", READER).replace(r#"["sh", "-c", program]"#, r#"["/nonexistent/program"]"#),
    );
    let window = build(&kinds, "Reader");
    window.set_shown(true);
    frame(&window);
    rig.pump("the failure", |rig| !rig.weather().last_error.is_empty());
    assert!(!available(&window));
    assert_eq!(variant(&window), "not-running");
    let weather = rig.weather();
    assert!(weather.wanted, "the config's own global is wanted");
    assert_eq!(weather.restarts, 1);
}

#[test]
fn a_callback_is_a_call_line_after_the_reads_line_it_comes_with() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let seen = marker(&dir, "seen");
    let kinds = rig.load(&config(&recorder(&seen), "", READ_AND_CALL));
    let window = build(&kinds, "ReadAndCall");
    window.set_shown(true);
    // the read and the call come in one event, with no frame in between
    window.instance().get_property("seen").unwrap();
    call(
        &window,
        "pick",
        &[Value::String("x".into()), Value::Number(4.0)],
    );
    rig.pump("the reads and call lines", |_| lines(&seen).len() >= 2);
    rig.settle(Duration::from_millis(200));
    assert_eq!(
        lines(&seen),
        [
            r#"{"reads":{"summary":null}}"#,
            r#"{"call":"pick","args":["x",4]}"#,
        ]
    );
}

#[test]
fn a_call_while_the_program_doesnt_run_is_dropped() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let seen = marker(&dir, "seen");
    let kinds = rig.load(&config(&recorder(&seen), "", READER));
    let window = build(&kinds, "Reader");
    call(&window, "refresh", &[]);
    window.set_shown(true);
    frame(&window);
    rig.pump("the program to run", |_| available(&window));
    rig.settle(Duration::from_millis(300));
    assert_eq!(
        lines(&seen),
        [r#"{"reads":{"summary":null}}"#],
        "the early call is gone"
    );
}

/// A shown window that reads `Weather.count` and asks the rate of `Weather.summary` `every`.
fn rater(name: &str, every: &str, reads_count: bool) -> String {
    format!(
        "export component {name} inherits LayerWindow {{
            starts-hidden: false;
            out property <string> seen: Weather.summary-every({every});
            out property <int> counted: {};
        }}",
        if reads_count { "Weather.count" } else { "0" }
    )
}

#[test]
fn the_counting_windows_reads_and_rates_reach_the_program_joined() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let (started, seen) = (marker(&dir, "started"), marker(&dir, "seen"));
    let kinds = rig.load(&config(
        &format!("echo run >> {}; {}", started.display(), recorder(&seen)),
        RATES,
        &format!(
            "{IDLE} {} {}",
            rater("Slow", "5s", true),
            rater("Fast", "2500ms", false)
        ),
    ));
    let (slow, fast) = (build(&kinds, "Slow"), build(&kinds, "Fast"));
    let idle = build(&kinds, "Idle");
    for window in [&idle, &slow, &fast] {
        window.set_shown(true);
        frame(window);
    }
    let last_is = |line: &str| lines(&seen).last().is_some_and(|last| last == line);
    rig.pump("the joined reads", |_| {
        last_is(r#"{"reads":{"count":null,"summary":2500}}"#)
    });
    assert_eq!(lines(&started), ["run"]);

    // a hidden window's rate doesn't count
    fast.set_shown(false);
    rig.pump("the slow window's reads", |_| {
        last_is(r#"{"reads":{"count":null,"summary":5000}}"#)
    });

    // a read that stops drops its key
    fast.set_shown(true);
    frame(&fast);
    slow.set_shown(false);
    rig.pump("the fast window's reads", |_| {
        last_is(r#"{"reads":{"summary":2500}}"#)
    });

    fast.set_shown(false);
    rig.pump("the program to stop", |rig| !rig.weather().running);
    fast.set_shown(true);
    frame(&fast);
    rig.pump("the program to start again", |_| lines(&started).len() == 2);
}

#[test]
fn a_rate_ask_is_answered_with_the_value_without_the_program() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let seen = marker(&dir, "seen");
    let kinds = rig.load(&config(
        &format!(r#"echo '{{"summary":"rain"}}'; {}"#, recorder(&seen)),
        RATES,
        &rater("Rated", "1s", false),
    ));
    let window = build(&kinds, "Rated");
    window.set_shown(true);
    frame(&window);
    rig.pump("the value", |_| {
        window.instance().get_property("seen").unwrap() == Value::String("rain".into())
    });
    rig.settle(Duration::from_millis(200));
    assert_eq!(
        lines(&seen),
        [r#"{"reads":{"summary":1000}}"#],
        "no ask line"
    );
}

/// A config whose interval program counts its runs in `runs`, and the window `Rated`, which asks
/// the rate of `Weather.summary` `every`.
fn counting(runs: &Path, every: &str) -> String {
    config(
        &format!(
            r#"echo x >> {runs}; echo "{{\"summary\":\"run $(wc -l < {runs})\"}}""#,
            runs = runs.display()
        ),
        &format!("out property <duration> script-interval: 3600s;\n {RATES}"),
        &rater("Rated", every, false),
    )
}

#[test]
fn an_interval_program_runs_at_the_asked_rate_when_it_is_faster_than_its_interval() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let runs = marker(&dir, "runs");
    let kinds = rig.load(&counting(&runs, "200ms"));
    let window = build(&kinds, "Rated");
    window.set_shown(true);
    frame(&window);
    rig.pump("runs at the asked rate", |_| lines(&runs).len() >= 3);
}

#[test]
fn an_interval_program_doesnt_run_at_a_rate_slower_than_its_interval() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let runs = marker(&dir, "runs");
    let kinds = rig.load(&counting(&runs, "7200s"));
    let window = build(&kinds, "Rated");
    window.set_shown(true);
    frame(&window);
    rig.pump("the first run", |_| lines(&runs).len() == 1);
    rig.settle(Duration::from_millis(700));
    assert_eq!(lines(&runs).len(), 1);
}

#[test]
fn a_query_is_asked_while_a_binding_calls_it_and_its_binding_runs_again_with_the_answer() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let log = marker(&dir, "stdin");
    // answers every ask with its id, in the shape of the callback it asked
    let kinds = rig.load(&config(
        &format!(
            r#"tee -a {} | sed -u -e 's/.*"ask":"forecast".*"id":\([0-9]*\)}}/{{"answer":\1,"value":"sunny"}}/' -e 's/.*"ask":"detail".*"id":\([0-9]*\)}}/{{"answer":\1,"value":{{"text":"warm","degrees":21}}}}/'"#,
            log.display()
        ),
        "pure callback forecast(string) -> string;\n pure callback detail(string, int) -> Detail;",
        r#"export component Asker inherits LayerWindow {
            starts-hidden: false;
            in property <string> city: "oslo";
            out property <string> forecast: Weather.forecast(root.city);
            out property <Detail> detail: Weather.detail(root.city, 2);
        }"#,
    ));
    let window = build(&kinds, "Asker");
    window.set_shown(true);
    let property = |name: &str| window.instance().get_property(name).unwrap();
    let pending = || match property("detail") {
        Value::Struct(detail) => detail.get_field("pending").cloned(),
        _ => None,
    };
    // the binding's first call finds nothing: the default, with `pending` set where it exists
    assert_eq!(text(property("forecast")), "");
    assert_eq!(pending(), Some(Value::Bool(true)));

    // after the frame the calls are live and the program is asked
    frame(&window);
    rig.pump("the answers", |_| {
        text(property("forecast")) == "sunny" && pending() == Some(Value::Bool(false))
    });
    let Value::Struct(detail) = property("detail") else {
        panic!("not a struct");
    };
    assert_eq!(
        detail.get_field("text"),
        Some(&Value::String("warm".into()))
    );
    assert_eq!(detail.get_field("degrees"), Some(&Value::Number(21.0)));
    let asked = lines(&log);
    for line in [
        r#""ask":"forecast","args":["oslo"],"id":"#,
        r#""ask":"detail","args":["oslo",2],"id":"#,
    ] {
        assert!(asked.iter().any(|asked| asked.contains(line)), "{asked:?}");
    }

    // another argument is another ask; the old one is forgotten after the frame
    window
        .instance()
        .set_property("city", Value::String("rome".into()))
        .unwrap();
    assert_eq!(text(property("forecast")), "");
    frame(&window);
    rig.pump("rome", |_| text(property("forecast")) == "sunny");
    let forecasts = || {
        lines(&log)
            .iter()
            .filter(|line| line.contains(r#""ask":"forecast""#))
            .count()
    };
    assert_eq!(forecasts(), 2, "oslo and rome, each once");

    // a hidden window's call isn't live; a shown window's is asked
    window.set_shown(false);
    rig.pump("the program to stop", |rig| !rig.weather().running);
    window.set_shown(true);
    frame(&window);
    rig.pump("the ask sent again", |_| forecasts() == 3);
}

#[test]
fn a_changed_script_restarts_the_program_whichever_window_is_left() {
    let mut rig = Rig::new();
    let kinds = rig.load(&config(
        r#"echo '{"summary":"first"}'; exec sleep 30"#,
        "",
        &format!(
            "{READER} export component Second inherits LayerWindow {{ starts-hidden: false; out property <string> seen: Weather.summary; }}"
        ),
    ));
    let first = build(&kinds, "Reader");
    let second = build(&kinds, "Second");
    for window in [&first, &second] {
        window.set_shown(true);
        frame(window);
    }
    rig.pump("the first script", |_| {
        text(get(&second, "summary")) == "first"
    });
    // the window connected first goes, as a per-output bar does with its output
    drop(first);
    set(
        &second,
        "program",
        Value::String(r#"echo '{"summary":"second"}'; exec sleep 30"#.into()),
    );
    rig.pump("the second script", |_| {
        text(get(&second, "summary")) == "second"
    });
}

#[test]
fn an_empty_script_is_not_running() {
    let mut rig = Rig::new();
    let kinds = rig.load(&config("x", "", READER).replace(r#"["sh", "-c", program]"#, "[]"));
    let window = build(&kinds, "Reader");
    window.set_shown(true);
    frame(&window);
    rig.settle(Duration::from_millis(200));
    assert!(!available(&window));
    assert_eq!(variant(&window), "not-running");
}

#[test]
fn an_interval_programs_first_values_show_and_a_changed_reads_line_runs_it_at_once() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let runs = marker(&dir, "runs");
    let kinds = rig.load(&config(
        &format!(
            r#"echo x >> {runs}; echo "{{\"summary\":\"run $(wc -l < {runs})\"}}""#,
            runs = runs.display()
        ),
        "out property <duration> script-interval: 3600s;",
        r"export component Toggle inherits LayerWindow {
            starts-hidden: false;
            in-out property <bool> more: false;
            out property <string> seen: Weather.summary;
            out property <int> counted: more ? Weather.count : 0;
        }",
    ));
    let window = build(&kinds, "Toggle");
    window.set_shown(true);
    frame(&window);
    rig.pump("the first run's values", |_| {
        text(get(&window, "summary")) == "run 1" && available(&window)
    });

    let started = Instant::now();
    window
        .instance()
        .set_property("more", Value::Bool(true))
        .unwrap();
    frame(&window);
    rig.pump("a run for the changed reads", |_| {
        text(get(&window, "summary")) == "run 2"
    });
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "waited for the interval"
    );
    rig.settle(Duration::from_millis(300));
    assert_eq!(lines(&runs).len(), 2, "unchanged reads run nothing");
}

#[test]
fn an_update_of_a_replaced_bindings_program_never_passes_for_the_new_ones() {
    let mut rig = Rig::new();
    let source = config(r#"echo '{"summary":"up"}'; exec sleep 30"#, "", READER);
    let kinds = rig.load(&source);
    let old = build(&kinds, "Reader");
    old.set_shown(true);
    frame(&old);
    rig.pump("the first program", |_| available(&old));

    // another declaration of the global: another binding
    let kinds = rig.load(&source.replace(
        "in property <int> count;",
        "in property <int> count;\n in property <int> other;",
    ));
    drop(old);
    let new = build(&kinds, "Reader");
    new.set_shown(true);
    frame(&new);
    rig.pump("the second program", |_| available(&new));
    rig.settle(Duration::from_millis(100));
    let before = rig.weather().snapshots;
    let service = rig.services.0.scripts.index_of("Weather").unwrap();
    // what the first program's run had on its way
    rig.services
        .update(service, 1, crate::services::Update::Changed);
    assert_eq!(rig.weather().snapshots, before);
}

#[test]
fn a_property_the_config_binds_keeps_its_binding() {
    let mut rig = Rig::new();
    let kinds = rig.load(&config(
        r#"echo '{"summary":"rain"}'; exec sleep 30"#,
        r#"in property <string> label: "at " + summary;"#,
        r"export component Labeled inherits LayerWindow {
            starts-hidden: false;
            out property <string> seen: Weather.label;
        }",
    ));
    let window = build(&kinds, "Labeled");
    window.set_shown(true);
    frame(&window);
    rig.pump("the label", |_| text(get(&window, "label")) == "at rain");
}

#[test]
fn a_reload_keeps_an_unchanged_scripts_program_and_what_it_printed() {
    let mut rig = Rig::new();
    let dir = tempfile::tempdir().unwrap();
    let started = marker(&dir, "started");
    let source = config(
        &format!(
            r#"echo run >> {}; echo '{{"summary":"up"}}'; exec sleep 30"#,
            started.display()
        ),
        "",
        READER,
    );
    let kinds = rig.load(&source);
    let old = build(&kinds, "Reader");
    old.set_shown(true);
    frame(&old);
    rig.pump("the program", |_| text(get(&old, "summary")) == "up");
    // a reload of the windows as the runtime makes it, with the global as it was
    let kinds = rig.load(&format!("{source}\n{IDLE}"));
    let freeze = rig.services.freeze();
    drop(old);
    let new = build(&kinds, "Reader");
    new.set_shown(true);
    frame(&new);
    rig.services.thaw(freeze);
    assert_eq!(text(get(&new, "summary")), "up", "what it printed stays");
    rig.settle(Duration::from_millis(300));
    assert!(available(&new));
    assert_eq!(lines(&started), ["run"], "the program runs on");
}

#[test]
fn a_windows_wants_in_the_stats_are_named_under_the_script_global() {
    let mut rig = Rig::new();
    let kinds = rig.load(&config(
        r#"echo '{"summary":"up"}'; exec sleep 30"#,
        "",
        READER,
    ));
    let window = build(&kinds, "Reader");
    window.set_shown(true);
    frame(&window);
    rig.pump("the program", |_| available(&window));
    assert_eq!(window.costs().demand, ["Weather.summary"]);
}

fn problems_of(source: &str) -> Vec<Diagnostic> {
    let library = Rc::new(Library::new([]));
    let compiled =
        config::compile_source(source, &library).unwrap_or_else(|errors| panic!("{errors:?}"));
    let window = compiled.windows.first().unwrap();
    declare(window, crate::library::RUNTIME_GLOBALS).problems
}

fn config_with(global: &str) -> String {
    format!(
        "import {{ LayerWindow, ServiceAvailability }} from \"@atria/lib.slint\";\nexport global Bad {{ {global} }}\nexport component Shown inherits LayerWindow {{}}\n"
    )
}

#[test]
fn declarations_the_runtime_cant_serve_are_problems_at_load() {
    let cases: [(&str, &str, &str); 12] = [
        (
            "out property <string> script: \"x\";",
            "`Bad.script` is `string`, not `[string]`",
            "declare it as `out property <[string]> script`",
        ),
        (
            "out property <[string]> script: [\"x\"]; out property <int> script-interval: 3;",
            "`Bad.script-interval` is `int`, not `duration`",
            "declare it as a `duration`",
        ),
        (
            "out property <[string]> script: [\"x\"]; pure callback ask(string) -> image;",
            "`Bad.ask` returns an `image`",
            "return a `string` path and pass it to `Images.contain` or `Images.cover`",
        ),
        (
            "out property <[string]> script: [\"x\"]; in property <image> icon;",
            "`Bad.icon` is an `image`",
            "declare a `string` and pass it to `Images.contain` or `Images.cover`",
        ),
        (
            "out property <[string]> script: [\"x\"]; in property <string> script-extra;",
            "`Bad.script-extra` starts with the reserved `script`",
            "rename the property",
        ),
        (
            "out property <duration> script-interval: 1s;",
            "`Bad` has `script…` properties but no `script`",
            "declare `out property <[string]> script`",
        ),
        (
            "out property <[string]> script: [\"x\"]; in-out property <bool> wants-forecast;",
            "`Bad.wants-forecast` is a wish",
            "read a property, ask a pure callback, or ask `<property>-every(interval)`",
        ),
        (
            "out property <[string]> script: [\"x\"]; in property <string> name; pure callback name-every(int) -> string;",
            "`Bad.name-every` has the wrong signature",
            "declare `pure callback name-every(duration) -> string`",
        ),
        (
            "out property <[string]> script: [\"x\"]; in property <string> name; pure callback name-every(duration) -> int;",
            "`Bad.name-every` has the wrong signature",
            "declare `pure callback name-every(duration) -> string`",
        ),
        (
            "out property <[string]> script: [\"x\"]; pure callback nothing-every(duration) -> string;",
            "`Bad.nothing-every` asks the rate of `nothing`, which the script doesn't fill",
            "declare `nothing` as an `in` property",
        ),
        (
            "out property <[string]> script: [\"x\"]; in property <string> unavailable-reason;",
            "`Bad.unavailable-reason` is not a script property",
            "declare `in property <ServiceAvailability> availability`",
        ),
        (
            "out property <[string]> script: [\"x\"]; in property <string> availability;",
            "`Bad.availability` is not a `ServiceAvailability`",
            "declare it as the `ServiceAvailability` of `@atria/lib.slint`",
        ),
    ];
    for (global, message, help) in cases {
        let problems = problems_of(&config_with(global));
        let [problem] = problems.as_slice() else {
            panic!("{global}: {problems:?}");
        };
        crate::check::assert_worded(problem);
        assert_eq!(problem.message, message, "{global}");
        assert_eq!(problem.help.as_deref(), Some(help), "{global}");
        assert_eq!(problem.primary, None);
    }
    let fine = config_with(
        "out property <[string]> script: [\"x\"]; out property <duration> script-interval: 1s; callback go(string); in property <bool> available; in property <ServiceAvailability> availability; in property <string> name; pure callback lookup(string) -> string; in property <int> level; pure callback level-every(duration) -> int;",
    );
    assert_eq!(problems_of(&fine), Vec::<Diagnostic>::new());
}

#[test]
fn library_and_config_globals_are_never_script_globals() {
    let library = Rc::new(Library::new([]));
    let compiled = config::compile_source(
        r#"
        import { LayerWindow } from "@atria/lib.slint";
        export global State { out property <[string]> script: ["x"]; }
        export global Saved { out property <[string]> script: ["x"]; }
        export global Settings { out property <[string]> script: ["x"]; }
        export global Mine { out property <[string]> script: ["x"]; }
        export component Shown inherits LayerWindow {}
        "#,
        &library,
    )
    .unwrap();
    let window = compiled.windows.first().unwrap();
    assert!(
        declare(window, &["Mine"]).scripts.is_empty(),
        "a library global"
    );
    let found: Vec<&str> = declare(window, &[])
        .scripts
        .iter()
        .map(|declaration| declaration.global)
        .collect();
    assert_eq!(found, ["Mine"]);
}

#[test]
fn a_logic_whose_changed_handler_reads_the_global_runs_its_program() {
    let mut rig = Rig::new();
    let kinds = rig.load(&config(
        r#"echo '{"summary":"up"}'; exec sleep 30"#,
        "",
        r"export component Watch inherits Logic {
            property <string> seen: Weather.summary;
            changed seen => { }
        }",
    ));
    let watch = build(&kinds, "Watch");
    watch.set_shown(true);
    walk(&watch);
    rig.pump("the program", |_| text(get(&watch, "summary")) == "up");
}

#[test]
fn a_hold_on_a_hidden_reader_starts_the_program_and_delivers_at_its_first_line() {
    let mut rig = Rig::new();
    let kinds = rig.load(&config(
        r#"echo '{"summary":"rain"}'; exec sleep 30"#,
        "",
        r"export component Panel inherits LayerWindow {
            starts-hidden: true;
            out property <string> seen: Weather.summary;
        }",
    ));
    let panel = build(&kinds, "Panel");
    assert!(!available(&panel));
    let mut hold = rig.services.hold(panel.uses(), Held::All);
    assert_eq!(
        hold.waits.len(),
        1,
        "the program started: it has a line to deliver"
    );
    let (_, name, wait) = hold.waits.pop().unwrap();
    assert_eq!(name, "Weather");
    let wait = RefCell::new(wait);
    let ready = || {
        let mut cx = std::task::Context::from_waker(Waker::noop());
        wait.borrow_mut().as_mut().poll(&mut cx) == Poll::Ready(())
    };
    rig.pump("the first line to be delivered", |_| ready());
    assert_eq!(
        text(get(&panel, "summary")),
        "rain",
        "the value is in the window when the wait ends"
    );
    rig.services.release(hold);
    rig.pump("the program to stop", |_| !available(&panel));
}

#[test]
fn an_empty_first_line_delivers_too() {
    let mut rig = Rig::new();
    let kinds = rig.load(&config(
        "echo '{}'; exec sleep 30",
        "",
        r"export component Panel inherits LayerWindow {
            starts-hidden: true;
            out property <string> seen: Weather.summary;
        }",
    ));
    let panel = build(&kinds, "Panel");
    let mut hold = rig.services.hold(panel.uses(), Held::All);
    let (_, _, wait) = hold.waits.pop().expect("the program started");
    let wait = RefCell::new(wait);
    rig.pump("the empty first line to be delivered", |_| {
        let mut cx = std::task::Context::from_waker(Waker::noop());
        wait.borrow_mut().as_mut().poll(&mut cx) == Poll::Ready(())
    });
    rig.services.release(hold);
    rig.pump("the program to stop", |_| !available(&panel));
}

#[test]
fn a_followed_program_has_left_when_it_goes_unavailable_or_stops_being_available() {
    use atria_core::{Availability, UnavailableReason};
    let unavailable = Availability::Unavailable {
        reason: UnavailableReason::Starting,
        detail: String::new(),
    };
    let mut up = false;
    assert!(!super::left(&mut up, &Availability::Starting));
    assert!(!super::left(&mut up, &Availability::Available));
    assert!(super::left(&mut up, &Availability::Starting), "restarted");
    assert!(super::left(&mut false, &unavailable), "never came up");
}

use atria_core::runtime::ServicesThread;
