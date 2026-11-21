//! The shell under test: its process, its directory, its log of actions, and the devices that act
//! on it.

use std::cell::{Cell, RefCell};
use std::env;
use std::fmt::Display;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use atria_headless_input::{Button, Devices};
use atria_ipc::{Request, Response, Selector, Stats, Why};

use crate::events::Events;
use crate::place;
use crate::session::Session;
use crate::window::Window;
use crate::{monotonic_ns, pause, request, retry, stats, timeout};

/// How long the screenshot of one output may take.
const SCREENSHOT: Duration = Duration::from_secs(3);

static SERIAL: AtomicU32 = AtomicU32::new(0);

thread_local! {
    // Devices hold libxkbcommon state and are not Send: one set per test thread, made on first
    // use and removed when the test's shell ends
    static DEVICES: RefCell<Option<Devices>> = const { RefCell::new(None) };
    // where the last `Pointer::move_to` of these devices put the pointer: a move to the same point
    // sends the window no event
    static POINTER_AT: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
}

const START_WITHIN: Duration = Duration::from_secs(30);
const QUIT_WITHIN: Duration = Duration::from_secs(5);

/// The resources of the shell's process at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footprint {
    /// Open file descriptors.
    pub fds: usize,
    /// Threads.
    pub threads: u64,
    /// Resident memory in KiB.
    pub rss_kib: u64,
}

/// What the kit did, with milliseconds since the test took the session.
#[derive(Debug)]
pub(crate) struct Log {
    start: Instant,
    lines: Mutex<Vec<String>>,
}

impl Log {
    pub(crate) fn new() -> Self {
        Self {
            start: Instant::now(),
            lines: Mutex::new(Vec::new()),
        }
    }

    pub(crate) fn record(&self, what: impl Display) {
        let line = format!("{:>7} ms  {what}", self.start.elapsed().as_millis());
        self.lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line);
    }

    /// Records an action the kit takes. Held until the action is done, the returned guard waits
    /// `ATRIA_TEST_SLOW_MS` when it drops, so a person watching sees the action land, and so
    /// the pause is outside what a timing measures.
    pub(crate) fn act(&self, what: impl Display) -> Slow {
        self.record(what);
        Slow(crate::watch::slow())
    }
}

/// The pause after an action; see [`Log::act`].
#[must_use = "the pause comes when this drops, after the action"]
pub(crate) struct Slow(Duration);

impl Drop for Slow {
    fn drop(&mut self) {
        if !self.0.is_zero() && !std::thread::panicking() {
            pause(self.0);
        }
    }
}

/// A shell started with `ATRIA_TEST_MODE=1` in the headless session, ended when it drops.
#[derive(Debug)]
#[must_use = "the shell ends when this drops"]
pub struct Shell {
    // none for a shell the kit did not start ([`Shell::attach`])
    child: Option<Child>,
    dir: PathBuf,
    log: Arc<Log>,
    // set by the calls that end the shell on purpose; a shell found ended without one crashed
    ended_on_purpose: bool,
    // held until the shell is gone: one shell at a time in a process, since two would share the
    // IPC socket and the keyboard focus
    session: Session,
}

/// A [`Shell`] with extra environment.
#[derive(Debug)]
pub struct ShellBuilder {
    binary: PathBuf,
    config: PathBuf,
    config_argument: ConfigArgument,
    env: Vec<(String, String)>,
    args: Vec<String>,
    config_loads: bool,
}

/// How the shell's binary is given its config directory.
#[derive(Clone, Copy, Debug)]
enum ConfigArgument {
    Flag,
    First,
}

impl ShellBuilder {
    /// For a binary that takes the config directory as its first argument instead of `--config`
    /// (the examples' own shells).
    #[must_use]
    pub fn config_as_first_argument(mut self) -> Self {
        self.config_argument = ConfigArgument::First;
        self
    }

    /// Sets an environment variable of the shell, over what the kit and the session set.
    #[must_use]
    pub fn env(mut self, key: &str, value: impl AsRef<str>) -> Self {
        self.env.push((key.to_owned(), value.as_ref().to_owned()));
        self
    }

    /// Gives the shell another command line argument, after its config (`--hot`).
    #[must_use]
    pub fn arg(mut self, argument: &str) -> Self {
        self.args.push(argument.to_owned());
        self
    }

    /// For a config that does not compile: the shell is up once its IPC answers, with no config
    /// loaded and the error window shown instead.
    #[must_use]
    pub fn config_may_fail(mut self) -> Self {
        self.config_loads = false;
        self
    }

    /// Starts the shell and waits until its IPC answers and its config is loaded.
    pub fn start(self) -> Shell {
        Shell::launch(&self)
    }
}

impl Shell {
    /// Starts `binary --config config` in the headless session and waits until its IPC answers
    /// and its config is loaded.
    ///
    /// The shell gets a directory of its own for `HOME` and the XDG directories, so nothing of the
    /// user's leaks in. Fails the test outside a headless session, when a shell already runs in
    /// it, and when this one does not come up.
    pub fn start(binary: &str, config: impl AsRef<Path>) -> Self {
        Self::builder(binary, config).start()
    }

    /// As [`start`](Self::start), with a chance to set environment first.
    pub fn builder(binary: &str, config: impl AsRef<Path>) -> ShellBuilder {
        ShellBuilder {
            binary: binary.into(),
            config: config.as_ref().to_owned(),
            config_argument: ConfigArgument::Flag,
            env: Vec::new(),
            args: Vec::new(),
            config_loads: true,
        }
    }

    /// A handle on whichever shell listens on the session's IPC socket, one that something else
    /// starts and stops (a terminal in a recording). It starts nothing and ends nothing, and waits
    /// for nothing: see [`up`](Self::up).
    pub fn attach() -> Self {
        let session = Session::require();
        Self {
            child: None,
            dir: fresh_dir(session.dir()),
            log: session.log(),
            ended_on_purpose: true,
            session,
        }
    }

    /// Whether a shell answers on the session's IPC socket and has loaded its config.
    pub fn up(&self) -> bool {
        stats().is_ok_and(|answer| answer.config.loads > 0)
    }

    fn launch(builder: &ShellBuilder) -> Self {
        let session = Session::require();
        assert!(
            stats().is_err(),
            "a shell already runs in this session: stop it first"
        );
        let dir = fresh_dir(session.dir());
        let state = |name: &str| dir.join(name);
        let log_file = fs::File::create(dir.join("shell.log")).unwrap_or_else(|error| {
            panic!("creating {}: {error}", dir.join("shell.log").display())
        });
        let mut command = Command::new(&builder.binary);
        match builder.config_argument {
            ConfigArgument::Flag => command.arg("--config").arg(&builder.config),
            ConfigArgument::First => command.arg(&builder.config),
        };
        command
            .args(&builder.args)
            .current_dir(&dir)
            .env("HOME", &dir)
            .env("XDG_CONFIG_HOME", state("config"))
            .env("XDG_DATA_HOME", state("data"))
            .env("XDG_STATE_HOME", state("state"))
            .env("XDG_CACHE_HOME", state("cache"))
            .env("ATRIA_TEST_MODE", "1")
            .stdin(Stdio::null())
            .stdout(log_file.try_clone().map_or(Stdio::null(), Stdio::from))
            .stderr(log_file);
        for (key, value) in &builder.env {
            command.env(key, value);
        }
        let child = command
            .spawn()
            .unwrap_or_else(|error| panic!("starting {}: {error}", builder.binary.display()));
        let mut shell = Self {
            child: Some(child),
            dir,
            log: session.log(),
            ended_on_purpose: false,
            session,
        };
        shell
            .log
            .record(format!("start {}", builder.config.display()));
        let up = retry(START_WITHIN, || {
            if let Some(status) = shell.exit_status() {
                return Err(format!("the shell exited: {status}"));
            }
            match stats() {
                Ok(answer) if answer.config.loads > 0 || !builder.config_loads => Ok(()),
                Ok(_) => Err("the config is not loaded".to_owned()),
                Err(error) => Err(error),
            }
        });
        // a panic here drops the shell, which keeps the artefacts and ends the process
        if let Err(seen) = up {
            panic!("the shell did not come up within {START_WITHIN:?}: {seen}");
        }
        shell.log.record("ready");
        shell
    }

    /// The shell's own directory: its `HOME`, its XDG directories and its `shell.log`.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A window by namespace.
    pub fn window(&self, namespace: &str) -> Window {
        Window {
            namespace: namespace.to_owned(),
            output: None,
            log: Arc::clone(&self.log),
        }
    }

    /// The session's fake services (see [`Session::fakes`]).
    pub fn fakes(&self) -> crate::Fakes {
        self.session.fakes()
    }

    /// Calls an IPC handler of the config; its returned string, if it returns one.
    pub fn call(&self, name: &str, args: &[&str]) -> Option<String> {
        let _slow = self.log.act(format!("call {name} {args:?}"));
        match Self::send(&Request::Call {
            name: name.to_owned(),
            args: args.iter().map(|&arg| arg.to_owned()).collect(),
            wait: false,
        }) {
            Response::Ok { value, .. } => value,
            other => panic!("call {name}: unexpected answer {other:?}"),
        }
    }

    /// Shows a window that starts hidden.
    pub fn show(&self, namespace: &str) {
        self.show_with(namespace, "");
    }

    /// Shows a window that starts hidden and hands it `argument` (`Surface.argument`).
    pub fn show_with(&self, namespace: &str, argument: &str) {
        let _slow = self.log.act(format!("show {namespace} {argument}"));
        Self::send(&Request::Show {
            namespace: namespace.to_owned(),
            argument: argument.to_owned(),
            output: None,
        });
    }

    /// Shows the instance of a `per-output` window that starts hidden on `output`.
    pub fn show_on(&self, namespace: &str, output: &str) {
        let _slow = self.log.act(format!("show {namespace} on {output}"));
        Self::send(&Request::Show {
            namespace: namespace.to_owned(),
            argument: String::new(),
            output: Some(output.to_owned()),
        });
    }

    /// Hides a window that starts hidden.
    pub fn hide(&self, namespace: &str) {
        let _slow = self.log.act(format!("hide {namespace}"));
        Self::send(&Request::Hide {
            namespace: namespace.to_owned(),
            output: None,
        });
    }

    /// Shows a window that starts hidden if it is hidden, and hides it otherwise.
    pub fn toggle(&self, namespace: &str) {
        let _slow = self.log.act(format!("toggle {namespace}"));
        Self::send(&Request::Toggle {
            namespace: namespace.to_owned(),
            output: None,
        });
    }

    /// Hides the instance of a `per-output` window that starts hidden on `output`.
    pub fn hide_on(&self, namespace: &str, output: &str) {
        let _slow = self.log.act(format!("hide {namespace} on {output}"));
        Self::send(&Request::Hide {
            namespace: namespace.to_owned(),
            output: Some(output.to_owned()),
        });
    }

    /// Reloads the config and settings, as `atria msg reload` does, and waits for the answer.
    ///
    /// # Errors
    ///
    /// The shell's refusal, with the file and line of a config that does not compile: the previous
    /// version keeps running then.
    pub fn reload(&self) -> Result<(), String> {
        let _slow = self.log.act("reload");
        request(&Request::Reload).map(|_| ())
    }

    /// Ends the shell with SIGKILL, as a crash does, and waits for it.
    pub fn kill(mut self) {
        self.log.record("kill");
        self.ended_on_purpose = true;
        // it may be gone already
        if let Some(child) = &mut self.child {
            drop(child.kill());
            drop(child.wait());
        }
    }

    /// Sends the shell SIGTERM, as `kill` or a service manager's stop does, and waits for it to end;
    /// its exit status. A shell that does not end within 5 s fails the test.
    pub fn terminate(mut self) -> ExitStatus {
        self.log.record("terminate");
        self.ended_on_purpose = true;
        let id = self
            .child
            .as_ref()
            .map_or_else(|| panic!("terminate: no process of the kit's"), Child::id);
        let sent = Command::new("kill")
            .args(["-TERM", &id.to_string()])
            .status();
        assert!(sent.is_ok_and(|status| status.success()), "kill -TERM");
        self.exited_within().unwrap_or_else(|| {
            panic!("the shell did not end within {QUIT_WITHIN:?} of SIGTERM");
        })
    }

    /// Asks the shell to quit and waits for it; whether it left with a success status. A shell
    /// that refuses to quit, or does not within 5 s, fails the test.
    pub fn quit(mut self) -> bool {
        self.log.record("quit");
        self.ended_on_purpose = true;
        Self::send(&Request::Quit);
        self.exited_within()
            .unwrap_or_else(|| panic!("the shell did not quit within {QUIT_WITHIN:?}"))
            .success()
    }

    /// Waits for a shell that ends by itself, as a greeter does once the login succeeds; its exit
    /// status. A shell that is still there after the timeout fails the test. Without this, a shell
    /// found ended when the test finishes counts as a crash.
    pub fn wait_for_exit(&mut self) -> ExitStatus {
        self.log.record("wait for the shell to exit");
        self.ended_on_purpose = true;
        let deadline = Instant::now() + timeout();
        loop {
            if let Some(status) = self.exit_status() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "the shell did not end within {:?}",
                timeout()
            );
            pause(Duration::from_millis(20));
        }
    }

    /// The exit status of the shell's process, once it has ended.
    fn exit_status(&mut self) -> Option<ExitStatus> {
        self.child.as_mut()?.try_wait().ok().flatten()
    }

    /// The shell's exit status, once it has ended; `None` if it hasn't within 5 s.
    fn exited_within(&mut self) -> Option<ExitStatus> {
        let deadline = Instant::now() + QUIT_WITHIN;
        loop {
            if let Some(status) = self.exit_status() {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            pause(Duration::from_millis(20));
        }
    }

    /// The shell's numbers now.
    pub fn stats(&self) -> Stats {
        stats().unwrap_or_else(|error| panic!("stats: {error}"))
    }

    /// What `atria msg why` answers for `global`: what each counting window reads, asks and
    /// places of it.
    pub fn why(&self, global: &str) -> Why {
        match request(&Request::Why {
            global: global.to_owned(),
        }) {
            Ok(Response::Ok { why: Some(why), .. }) => *why,
            other => panic!("why {global}: {other:?}"),
        }
    }

    /// Waits until the service of `global` is up, since a handler hears only the changes after it.
    pub fn wait_until_available(&self, global: &str) {
        crate::eventually(&format!("the {global} service"), || {
            self.stats()
                .services
                .iter()
                .any(|service| service.global == global && service.available == Some(true))
        });
    }

    /// Every shown window of the shell and where the kit places it, for a test of where windows
    /// sit (see [`Placed`](crate::Placed)).
    ///
    /// # Errors
    ///
    /// When the shell or the compositor does not answer, or a window has no output.
    pub fn placements(&self) -> Result<Vec<crate::Placed>, String> {
        place::placements(&stats()?)
    }

    /// The virtual keyboard of the session, made on first use and kept until the shell ends.
    pub fn keyboard(&self) -> Keyboard<'_> {
        Keyboard::new(&self.log)
    }

    /// The virtual pointer of the session, made on first use and kept (position included) until the
    /// shell ends.
    pub fn pointer(&self) -> Pointer<'_> {
        Pointer::new(&self.log)
    }

    /// What the shell logged so far (`shell.log`), for a test of what it says at `debug` level.
    pub fn log_text(&self) -> String {
        fs::read_to_string(self.dir.join("shell.log")).unwrap_or_default()
    }

    /// The shell's test events (docs/testing.md): what a test waits on for facts inside the shell.
    pub fn events(&self) -> Events {
        Events::new(Arc::clone(&self.log))
    }

    /// How many lines of the shell's log contain `needle`; for a test of what the shell says, not
    /// of what happened (that is [`Shell::events`]).
    pub fn log_count(&self, needle: &str) -> usize {
        self.log_text()
            .lines()
            .filter(|line| line.contains(needle))
            .count()
    }

    /// The shell's open file descriptors, its threads and its resident memory in KiB now, from
    /// `/proc`, for a test that a misuse leaves nothing behind.
    pub fn footprint(&self) -> Footprint {
        let pid = self.child.as_ref().map_or_else(
            || panic!("a footprint needs a shell this test started"),
            Child::id,
        );
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let status = fs::read_to_string(proc.join("status")).unwrap_or_default();
        let field = |name: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|number| number.parse::<u64>().ok())
                .unwrap_or_default()
        };
        Footprint {
            fds: fs::read_dir(proc.join("fd")).map_or(0, Iterator::count),
            threads: field("Threads:"),
            rss_kib: field("VmRSS:"),
        }
    }

    /// The text on the session's clipboard.
    pub fn clipboard(&self) -> String {
        let output = Command::new("wl-paste")
            .arg("--no-newline")
            .output()
            .unwrap_or_else(|error| panic!("running wl-paste: {error}"));
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// How long after the process started the window's first frame was committed; waits for it.
    pub fn first_frame(&self, window: &Window) -> Duration {
        let millis = retry(timeout(), || {
            window
                .try_stats()?
                .and_then(|stats| stats.first_frame_ms)
                .ok_or_else(|| "no first frame".to_owned())
        })
        .unwrap_or_else(|seen| panic!("{}: {seen} within {:?}", window.describe(), timeout()));
        self.log
            .record(format!("first frame of {}: {millis} ms", window.describe()));
        Duration::from_millis(millis)
    }

    /// Runs `action` and returns how long until the window committed a frame after being shown:
    /// the window's `shown_frame_ns` against this process's `CLOCK_MONOTONIC` from before the
    /// action.
    pub fn opens<R>(&self, window: &Window, action: impl FnOnce() -> R) -> Duration {
        let before = monotonic_ns();
        action();
        let at = retry(timeout(), || {
            window
                .try_stats()?
                .and_then(|stats| stats.shown_frame_ns)
                .filter(|&at| at > before)
                .ok_or_else(|| "no frame since the action".to_owned())
        })
        .unwrap_or_else(|seen| panic!("{} did not open: {seen}", window.describe()));
        let took = Duration::from_nanos(at - before);
        self.log.record(format!(
            "{} opened in {} ms",
            window.describe(),
            took.as_millis()
        ));
        took
    }

    /// Prints `e2e timing <name>: <ms> ms (budget <ms> ms)`, and fails the test when `measured`
    /// is over `limit`, unless `ATRIA_TEST_TIMING=report`, which only prints.
    pub fn budget(&self, name: &str, measured: Duration, limit: Duration) {
        let line = format!(
            "e2e timing {name}: {} ms (budget {} ms)",
            measured.as_millis(),
            limit.as_millis()
        );
        eprintln!("{line}");
        self.log.record(&line);
        let report_only = env::var("ATRIA_TEST_TIMING").is_ok_and(|mode| mode == "report");
        assert!(report_only || measured <= limit, "{line}: over budget");
    }

    fn send(request_line: &Request) -> Response {
        request(request_line).unwrap_or_else(|error| panic!("{error}"))
    }

    /// A picture of each output that is on, `screenshot-<output>.png`. Best effort: the shell may
    /// be the thing that failed, and grim waits for a frame an output that is off never draws, so
    /// it gets [`SCREENSHOT`] and is killed after.
    fn screenshot(&self) {
        let outputs = place::outputs().unwrap_or_default();
        for output in outputs.iter().filter(|output| output.powered) {
            let file = self.dir.join(format!("screenshot-{}.png", output.name));
            let Ok(mut grim) = Command::new("grim")
                .arg("-o")
                .arg(&output.name)
                .arg(file)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                return;
            };
            let deadline = Instant::now() + SCREENSHOT;
            while matches!(grim.try_wait(), Ok(None)) {
                if Instant::now() >= deadline {
                    drop(grim.kill());
                    drop(grim.wait());
                    break;
                }
                pause(Duration::from_millis(20));
            }
        }
    }

    /// What a failed test leaves to look at, in the shell's directory.
    fn keep_artefacts(&self) {
        self.screenshot();
        if let Ok(stats) = stats() {
            for window in stats.windows.iter().filter(|window| window.shown) {
                if let Ok(Response::Ok { elements, .. }) = request(&Request::Elements {
                    namespace: window.namespace.clone(),
                    selector: Selector::default(),
                    output: window.output.clone(),
                }) {
                    write(
                        &self.dir.join(format!("elements-{}.json", window.namespace)),
                        serde_json::to_string_pretty(&elements).unwrap_or_default(),
                    );
                }
            }
            write(
                &self.dir.join("stats.json"),
                serde_json::to_string_pretty(&stats).unwrap_or_default(),
            );
        }
        let actions = self
            .log
            .lines
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut evidence = actions.join("\n");
        evidence.push_str("\n--- shell events ---\n");
        evidence.push_str(&crate::events::all().join("\n"));
        write(&self.dir.join("actions.log"), evidence);
        let shell_log = fs::read_to_string(self.dir.join("shell.log")).unwrap_or_default();
        let lines: Vec<&str> = shell_log.lines().collect();
        eprintln!(
            "e2e: artefacts kept in {}\n--- last lines of shell.log ---\n{}",
            self.dir.display(),
            lines
                .get(lines.len().saturating_sub(30)..)
                .unwrap_or_default()
                .join("\n")
        );
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let crashed = self
            .child
            .as_mut()
            .and_then(|child| ended_by_itself(child, self.ended_on_purpose));
        if std::thread::panicking() || crashed.is_some() {
            self.keep_artefacts();
        }
        // the shell may be gone already; the kill below is the backstop
        if self.child.is_some() {
            drop(request(&Request::Quit));
            // a shell that is still there after the wait is killed next
            self.exited_within();
            if let Some(child) = &mut self.child {
                drop(child.kill());
                drop(child.wait());
            }
        }
        drop_devices();
        // a panic during an unwind aborts the test binary, and the first failure is the one to read
        if let Some(status) = crashed
            && !std::thread::panicking()
        {
            panic!("the shell ended on its own before the test did: {status}");
        }
    }
}

/// The exit status of a shell that ended without the test asking it to. Such a shell crashed, and
/// the absence checks that ran after it must not pass for that.
fn ended_by_itself(child: &mut Child, on_purpose: bool) -> Option<ExitStatus> {
    if on_purpose {
        return None;
    }
    child.try_wait().ok().flatten()
}

/// Removes this thread's virtual devices: they go with the shell or the session, and the next test
/// makes its own.
pub(crate) fn drop_devices() {
    drop(DEVICES.take());
    POINTER_AT.set(None);
}

fn write(path: &Path, contents: String) {
    // best effort: the artefacts of a failed test are not worth a second failure
    drop(fs::write(path, contents));
}

/// A new directory `<session>/e2e/<test name>-<n>`, never an earlier run's.
fn fresh_dir(session: &Path) -> PathBuf {
    let name = std::thread::current()
        .name()
        .unwrap_or("test")
        .replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "-");
    loop {
        let n = SERIAL.fetch_add(1, Ordering::Relaxed);
        let dir = session.join("e2e").join(format!("{name}-{n}"));
        match fs::create_dir_all(dir.parent().unwrap_or(session))
            .and_then(|()| fs::create_dir(&dir))
        {
            Ok(()) => return dir,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("creating {}: {error}", dir.display()),
        }
    }
}

/// Runs `action` on the test's virtual devices, created on first use.
fn with_devices<R>(
    action: impl FnOnce(&mut Devices) -> Result<R, atria_headless_input::Error>,
) -> R {
    DEVICES.with_borrow_mut(|slot| {
        let devices = slot.get_or_insert_with(|| {
            Devices::connect().unwrap_or_else(|error| panic!("virtual input devices: {error}"))
        });
        action(devices).unwrap_or_else(|error| panic!("input: {error}"))
    })
}

/// Plugs in the test's virtual devices if they aren't yet: the seat has a keyboard, and so a
/// window can be given it, only while a device exists.
pub(crate) fn plug_devices() {
    with_devices(|_| Ok(()));
}

/// The session's virtual keyboard. Keys go to whatever the compositor has focused.
#[derive(Debug)]
pub struct Keyboard<'a> {
    log: &'a Log,
}

impl<'a> Keyboard<'a> {
    pub(crate) fn new(log: &'a Log) -> Self {
        Self { log }
    }

    /// Types `text` on the us layout, Shift where a character needs it.
    pub fn type_text(&self, text: &str) {
        let _slow = self.log.act(format!("type {text:?}"));
        with_devices(|devices| devices.type_text(text));
    }

    /// Presses and releases a key by keysym name (`Return`, `Escape`, `a`).
    pub fn key(&self, keysym: &str) {
        let _slow = self.log.act(format!("key {keysym}"));
        with_devices(|devices| devices.key(keysym));
    }

    /// Destroys the virtual keyboard and pointer and waits until the compositor has removed them,
    /// as a keyboard that's unplugged or falls asleep does; the next input makes them again. With
    /// no other device, the seat has no keyboard until then.
    pub fn unplug(&self) {
        let _slow = self.log.act("unplug");
        POINTER_AT.set(None);
        if let Some(devices) = DEVICES.with_borrow_mut(Option::take) {
            devices
                .finish()
                .unwrap_or_else(|error| panic!("unplugging the virtual devices: {error}"));
        }
    }

    /// Plugs in a second virtual keyboard, which stays until the returned [`SpareKeyboard`] is
    /// dropped. A keyboard that sends no key is not the seat's active one, so the spare takes no
    /// part in input until it types.
    pub fn spare(&self) -> SpareKeyboard<'a> {
        let _slow = self.log.act("plug a spare keyboard");
        SpareKeyboard {
            devices: Devices::connect()
                .unwrap_or_else(|error| panic!("virtual input devices: {error}")),
            log: self.log,
        }
    }

    /// Presses a key by keysym name and keeps it held until [`release`](Self::release), as a
    /// modifier held across other keys.
    pub fn press(&self, keysym: &str) {
        let _slow = self.log.act(format!("press {keysym}"));
        with_devices(|devices| devices.press(keysym));
    }

    /// Releases a key held by [`press`](Self::press).
    pub fn release(&self, keysym: &str) {
        let _slow = self.log.act(format!("release {keysym}"));
        with_devices(|devices| devices.release(keysym));
    }

    /// Presses a chord such as `Ctrl+a` or `Alt+Tab`.
    pub fn chord(&self, chord: &str) {
        let _slow = self.log.act(format!("chord {chord}"));
        with_devices(|devices| devices.chord(chord));
    }
}

/// A second virtual keyboard, from [`Keyboard::spare`]. Removed when dropped.
#[derive(Debug)]
#[must_use = "the keyboard is removed when this drops"]
pub struct SpareKeyboard<'a> {
    devices: Devices,
    log: &'a Log,
}

impl SpareKeyboard<'_> {
    /// Types `text` on the us layout, which makes this the seat's active keyboard.
    pub fn type_text(&mut self, text: &str) {
        let _slow = self.log.act(format!("spare types {text:?}"));
        self.devices
            .type_text(text)
            .unwrap_or_else(|error| panic!("input: {error}"));
    }

    /// Presses a chord such as `Ctrl+a`.
    pub fn chord(&mut self, chord: &str) {
        let _slow = self.log.act(format!("spare chord {chord}"));
        self.devices
            .chord(chord)
            .unwrap_or_else(|error| panic!("input: {error}"));
    }

    /// Presses and releases a key by keysym name.
    pub fn key(&mut self, keysym: &str) {
        let _slow = self.log.act(format!("spare key {keysym}"));
        self.devices
            .key(keysym)
            .unwrap_or_else(|error| panic!("input: {error}"));
    }
}

/// The session's virtual pointer, in the logical coordinates of the output layout.
#[derive(Debug)]
pub struct Pointer<'a> {
    log: &'a Log,
}

impl<'a> Pointer<'a> {
    pub(crate) fn new(log: &'a Log) -> Self {
        Self { log }
    }

    /// Moves the pointer to a point of the output layout.
    pub fn move_to(&self, x: i32, y: i32) {
        let _slow = self.log.act(format!("move pointer to {x},{y}"));
        // outputs plugged in, unplugged or scaled since the devices were made move the layout
        with_devices(|devices| {
            devices.refresh_layout()?;
            devices.move_to(x, y)
        });
        POINTER_AT.set(Some((x, y)));
    }

    /// Moves the pointer along the lines between `points`, one motion every `step` pixels (at
    /// least one), as fast as the devices take them: a flood of motion events.
    pub fn sweep(&self, points: &[(i32, i32)], step: i32) {
        let step = i64::from(step.max(1));
        for pair in points.windows(2) {
            let [(from_x, from_y), (to_x, to_y)] = *pair else {
                continue;
            };
            let (dx, dy) = (i64::from(to_x - from_x), i64::from(to_y - from_y));
            let steps = (dx.abs().max(dy.abs()) + step - 1) / step;
            for index in 1..=steps.max(1) {
                let along = |from: i32, delta: i64| {
                    i32::try_from(i64::from(from) + delta * index / steps.max(1)).unwrap_or(from)
                };
                self.move_to(along(from_x, dx), along(from_y, dy));
            }
        }
    }

    /// Where the last move of this thread's devices put the pointer, in the output layout.
    pub fn position() -> Option<(i32, i32)> {
        POINTER_AT.get()
    }

    /// Whether the last move of this thread's devices put the pointer on `(x, y)`, so another move
    /// there sends no motion.
    pub(crate) fn is_at(x: i32, y: i32) -> bool {
        POINTER_AT.get() == Some((x, y))
    }

    /// Clicks the left button where the pointer is.
    pub fn click(&self) {
        self.click_with(Button::Left);
    }

    /// Clicks `button` where the pointer is.
    pub fn click_with(&self, button: Button) {
        let _slow = self.log.act(format!("click {button:?}"));
        with_devices(|devices| devices.click(button));
    }

    /// Presses `button` and keeps it held until [`release`](Self::release).
    pub fn press(&self, button: Button) {
        let _slow = self.log.act(format!("press {button:?}"));
        with_devices(|devices| devices.down(button));
    }

    /// Releases `button`.
    pub fn release(&self, button: Button) {
        let _slow = self.log.act(format!("release {button:?}"));
        with_devices(|devices| devices.up(button));
    }

    /// Turns the wheel by `notches` where the pointer is; a positive count scrolls down.
    pub fn scroll(&self, notches: i32) {
        let _slow = self.log.act(format!("scroll {notches}"));
        with_devices(|devices| devices.scroll(notches));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(program: &str) -> Child {
        Command::new(program)
            .spawn()
            .unwrap_or_else(|error| panic!("running {program}: {error}"))
    }

    #[test]
    fn a_shell_that_ended_by_itself_is_found() {
        let mut child = run("true");
        child.wait().unwrap();
        assert!(ended_by_itself(&mut child, false).is_some_and(|status| status.success()));
    }

    #[test]
    fn a_shell_that_ended_on_purpose_is_not_a_crash() {
        let mut child = run("true");
        child.wait().unwrap();
        assert!(ended_by_itself(&mut child, true).is_none());
    }

    #[test]
    fn a_shell_that_still_runs_has_not_ended() {
        let mut child = Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap_or_else(|error| panic!("running sleep: {error}"));
        assert!(ended_by_itself(&mut child, false).is_none());
        drop(child.kill());
        drop(child.wait());
    }
}
