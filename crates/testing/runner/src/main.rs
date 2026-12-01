//! `e2e-run`: runs the end-to-end suites, each test in a free session of a pool, retries a
//! failure once and reports it as flaky if it then passes, and repeats the tests under load for
//! the stability gate (docs/testing.md, "Running the suites").
//!
//! Its sessions are `e2e<pid>-<i>`. Each runs the tray suite before its fakes start and the lock
//! suite last, with `ATRIA_INPUT_METHOD` unset and the target's `debug` first on the `PATH`.

#![allow(
    missing_docs,
    reason = "a test tool for this repository, not a published interface"
)]
#![expect(
    unreachable_pub,
    reason = "the modules of a binary share their items with `pub`"
)]

mod pool;
mod report;
mod sched;
mod session;
mod suites;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use clap::{Parser, ValueEnum};
use rustix::process::{Pid, Signal, kill_process};
use tokio::signal::unix::{SignalKind, signal};
use tokio_util::sync::CancellationToken;

use pool::{Stop, drain, tmpfs_usage};
use report::Report;
use sched::Scheduler;
use session::{Runner, Sessions};
use suites::{Phase, Suite, Workspace};

/// The runtime tmpfs use at which no test starts.
const TMPFS_LIMIT: u64 = 80;
/// Sessions when `--sessions` is not given: see docs/testing.md.
const DEFAULT_SESSIONS: usize = 4;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Error(String);

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[expect(clippy::print_stderr, reason = "the runner's progress is its output")]
pub fn say(line: &str) {
    eprintln!("e2e-run: {line}");
}

#[expect(clippy::print_stdout, reason = "the report is the runner's output")]
fn out(text: &str) {
    println!("{text}");
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Compositor {
    Sway,
    Hyprland,
    Niri,
}

/// Runs the end-to-end suites in a pool of headless sessions.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Args {
    /// Run only the tests whose name contains one of these.
    filter: Vec<String>,
    /// Leave out the tests whose name contains one of these (the tray's needs
    /// `ATRIA_TEST_TRAY_INDICATOR`, a Nix build).
    #[arg(long)]
    skip: Vec<String>,
    /// Sessions in the pool (4; 1 with `--watch`).
    #[arg(long, short = 'j')]
    sessions: Option<usize>,
    /// The compositor of the sessions.
    #[arg(long, value_enum, default_value = "sway")]
    compositor: Compositor,
    /// Suites to run, by `package:target`, package or target; the default is every end-to-end
    /// suite.
    #[arg(long, value_delimiter = ',')]
    suite: Vec<String>,
    /// Run what an earlier run built, with no cargo build.
    #[arg(long, conflicts_with = "bins")]
    no_build: bool,
    /// Run the selected tests one after another in one session you can watch (`headless watch`;
    /// the viewer line is printed first), in the foreground with the output shown, a failing test
    /// waiting for Enter, no timeout and no retry.
    #[arg(long, conflicts_with = "bins")]
    watch: bool,
    /// Run the test binaries this file lists (a line of package, target, executable and package
    /// directory, tab-separated) with no cargo at all, on the `PATH` it has.
    #[arg(long)]
    bins: Option<PathBuf>,
    /// Run each selected test this many times, with no retry: every run counts.
    #[arg(long, default_value_t = 1, conflicts_with = "watch")]
    repeat: usize,
    /// Keep this many busy loops at nice 19 for the whole run.
    #[arg(long, default_value_t = 0, conflicts_with = "watch")]
    load: usize,
    /// Fail the run on a flaky test.
    #[arg(long)]
    strict: bool,
    /// Where a failed run's logs and screenshots are copied.
    #[arg(long)]
    artefacts: Option<PathBuf>,
    /// Write the report as JSON.
    #[arg(long)]
    report: Option<PathBuf>,
    /// Seconds one test may take.
    #[arg(long, default_value_t = 180)]
    timeout: u64,
}

impl Args {
    fn sessions(&self) -> usize {
        self.sessions
            .unwrap_or(if self.watch { 1 } else { DEFAULT_SESSIONS })
    }
}

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            say(&format!("no runtime: {error}"));
            return ExitCode::from(2);
        }
    };
    match runtime.block_on(run(Args::parse())) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            say(&format!("{error}"));
            ExitCode::from(2)
        }
    }
}

/// Runs cargo with `args` in the caller's environment; its stdout when it is wanted.
fn cargo(args: &[OsString], capture: bool) -> Result<String, Error> {
    let mut command = Command::new("cargo");
    command.args(args).stderr(Stdio::inherit());
    if !capture {
        command.stdout(Stdio::inherit());
    }
    let output = command
        .output()
        .map_err(|error| Error::new(format!("running cargo: {error}")))?;
    if !output.status.success() {
        return Err(Error::new(format!("cargo {args:?} failed")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn strings(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

/// Builds what the suites need and returns the test executables.
fn build(targets: &[suites::Target]) -> Result<Vec<Suite>, Error> {
    let mut args = strings(&[
        "test",
        "--no-run",
        "--message-format=json-render-diagnostics",
    ]);
    let mut packages: Vec<&str> = Vec::new();
    let mut names: Vec<&str> = Vec::new();
    for target in targets {
        if !packages.contains(&target.package.as_str()) {
            packages.push(&target.package);
        }
        if !names.contains(&target.name.as_str()) {
            names.push(&target.name);
        }
    }
    for package in packages {
        args.extend(strings(&["-p", package]));
    }
    for name in names {
        args.extend(strings(&["--test", name]));
    }
    let artifacts = suites::parse_artifacts(&cargo(&args, true)?);
    cargo(
        &strings(&[
            "build",
            "-p",
            "atria",
            "-p",
            "atria-headless-fakes",
            "-p",
            "atria-headless-input",
        ]),
        false,
    )?;
    // after the tests: it builds the helper beside the lock-shell test with its test config dir
    cargo(
        &strings(&[
            "build",
            "-p",
            "atria-lock-pam",
            "--features",
            "test-confdir",
            "--bins",
        ]),
        false,
    )?;
    suites::suites(targets, &artifacts)
}

fn cache_path(target_dir: &Path) -> PathBuf {
    target_dir.join("e2e-run").join("suites.json")
}

/// Busy loops at nice 19, for the stability gate.
fn start_load(count: usize) -> Result<Vec<Child>, Error> {
    let mut loops = Vec::new();
    for _ in 0..count {
        let child = Command::new("nice")
            .args(["-n", "19", "sh", "-c", "while :; do :; done"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .map_err(|error| Error::new(format!("starting a busy loop: {error}")))?;
        loops.push(child);
    }
    Ok(loops)
}

/// Kills the loops by PID and waits for them.
fn stop_load(loops: &mut Vec<Child>) {
    for child in loops.drain(..) {
        if let Some(pid) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) {
            kill_process(pid, Signal::KILL).unwrap_or_default();
        }
        let mut child = child;
        drop(child.wait());
    }
}

struct Plan {
    suites: Vec<Suite>,
    /// `(suite index, name)`
    tests: Vec<(usize, String)>,
}

fn plan(workspace: &Workspace, args: &Args, started: &mut f64) -> Result<Plan, Error> {
    let targets = suites::select(&workspace.targets, &args.suite);
    if targets.is_empty() {
        return Err(Error::new("no suite matches"));
    }
    let cache = cache_path(&workspace.target_dir);
    let built = Instant::now();
    let found: Vec<Suite> = if let Some(file) = &args.bins {
        let text = fs::read_to_string(file)
            .map_err(|error| Error::new(format!("{}: {error}", file.display())))?;
        let (_, artifacts) = suites::parse_bins(&text)?;
        suites::suites(&targets, &artifacts)?
    } else if args.no_build {
        let text = fs::read_to_string(&cache).map_err(|_missing| {
            Error::new("--no-build needs an earlier run's build; run once without it")
        })?;
        let all: Vec<Suite> = serde_json::from_str(&text)
            .map_err(|error| Error::new(format!("{}: {error}", cache.display())))?;
        let wanted: Vec<String> = targets.iter().map(suites::Target::id).collect();
        all.into_iter()
            .filter(|suite| wanted.contains(&suite.id))
            .collect()
    } else {
        let found = build(&targets)?;
        let mut all: BTreeMap<String, Suite> = fs::read_to_string(&cache)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<Suite>>(&text).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|suite| (suite.id.clone(), suite))
            .collect();
        all.extend(found.iter().map(|suite| (suite.id.clone(), suite.clone())));
        if let Some(parent) = cache.parent()
            && fs::create_dir_all(parent).is_ok()
            && let Ok(text) = serde_json::to_string(&all.values().collect::<Vec<_>>())
        {
            drop(fs::write(&cache, text));
        }
        found
    };
    *started = built.elapsed().as_secs_f64();
    if found.is_empty() {
        return Err(Error::new("no suite was built"));
    }
    let mut suites_found = found;
    suites_found.sort_by(|a, b| a.phase().cmp(&b.phase()).then_with(|| a.id.cmp(&b.id)));
    let mut tests = Vec::new();
    for (index, suite) in suites_found.iter().enumerate() {
        for name in suites::list(suite)? {
            if selected(&name, &args.filter, &args.skip) {
                tests.push((index, name));
            }
        }
    }
    if tests.is_empty() {
        return Err(Error::new("no test matches"));
    }
    Ok(Plan {
        suites: suites_found,
        tests,
    })
}

async fn run(args: Args) -> Result<bool, Error> {
    if args.sessions() == 0 || args.repeat == 0 {
        return Err(Error::new("--sessions and --repeat are at least 1"));
    }
    if args.watch && args.sessions() > 1 {
        return Err(Error::new(
            "--watch runs in one session: no --sessions above 1",
        ));
    }
    let workspace = match &args.bins {
        Some(file) => suites::prebuilt(file)?,
        None => suites::metadata()?,
    };
    let mut build_secs = 0.0;
    let plan = plan(&workspace, &args, &mut build_secs)?;
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| Error::new("XDG_RUNTIME_DIR is not set"))?;
    let root = runtime_dir.join("atria-headless");
    let prefix = format!("e2e{}", std::process::id());
    let interrupted = Arc::new(AtomicBool::new(false));
    let sessions = Arc::new(Sessions {
        fakes_bin: args
            .bins
            .is_none()
            .then(|| workspace.target_dir.join("debug/headless-fakes")),
        interrupt: Arc::clone(&interrupted),
        root: root.clone(),
        names: session::names(&prefix, args.sessions()),
        prefix: prefix.clone(),
        compositor: match args.compositor {
            Compositor::Sway => atria_headless::Compositor::Sway,
            Compositor::Hyprland => atria_headless::Compositor::Hyprland,
            Compositor::Niri => atria_headless::Compositor::Niri,
        },
        bin: args
            .bins
            .is_none()
            .then(|| workspace.target_dir.join("debug")),
    });

    let cancel = CancellationToken::new();
    let mut interrupt =
        signal(SignalKind::interrupt()).map_err(|error| Error::new(format!("signals: {error}")))?;
    let mut terminate =
        signal(SignalKind::terminate()).map_err(|error| Error::new(format!("signals: {error}")))?;
    let on_signal = cancel.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = interrupt.recv() => {}
                _ = terminate.recv() => {}
            }
            // the cleanup runs to its end: a second signal changes nothing
            say("stopping: ending the sessions and removing what they left");
            on_signal.cancel();
            interrupted.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    });

    say(&format!(
        "{} tests of {} suites, {} sessions {}",
        plan.tests.len(),
        plan.suites.len(),
        args.sessions(),
        prefix
    ));
    let mut loops = Vec::new();
    let outcome = pooled(
        &args, &plan, &sessions, &root, &workspace, &cancel, &mut loops,
    )
    .await;
    // everything below runs after a signal, an error and a normal end alike
    stop_load(&mut loops);
    if let Err(error) = sessions.stop().await {
        say(&format!("{error}"));
    }
    let removed = session::remove_dirs(&root, &prefix);
    say(&format!("removed {} session directories", removed.len()));
    let mut report = outcome?;
    report.build_secs = build_secs;
    out(&report.text());
    if let Some(file) = &args.report {
        let json = serde_json::to_string_pretty(&report)
            .map_err(|error| Error::new(format!("the report: {error}")))?;
        fs::write(file, json)
            .map_err(|error| Error::new(format!("{}: {error}", file.display())))?;
    }
    Ok(report.success(args.strict) && !cancel.is_cancelled())
}

/// Starts the sessions; for `--watch`, the view of the one, and prints the line that opens it.
async fn start_sessions(args: &Args, sessions: &Arc<Sessions>) -> Result<(), Error> {
    sessions.start().await?;
    if !args.watch {
        return Ok(());
    }
    let name = sessions.names.first().cloned().unwrap_or_default();
    let session = sessions.session(&name)?;
    let socket = session::blocking(move || session.watch())
        .await?
        .map_err(|error| Error::new(format!("the view of {name}: {error}")))?;
    say(&format!("watch with: vncviewer {}", socket.display()));
    Ok(())
}

/// Starts the sessions and the load, runs the plan and builds the report. The caller cleans up.
async fn pooled(
    args: &Args,
    plan: &Plan,
    sessions: &Arc<Sessions>,
    root: &Path,
    workspace: &Workspace,
    cancel: &CancellationToken,
    loops: &mut Vec<Child>,
) -> Result<Report, Error> {
    let artefacts = args.artefacts.clone().unwrap_or_else(|| {
        workspace
            .target_dir
            .join("e2e-run/artefacts")
            .join(&sessions.prefix)
    });
    let retry = args.repeat == 1 && !args.watch;
    let started = Instant::now();
    start_sessions(args, sessions).await?;
    *loops = start_load(args.load)?;
    let runner = Arc::new(Runner {
        sessions: Arc::clone(sessions),
        suites: plan.suites.clone(),
        tests: plan.tests.clone(),
        artefacts,
        timeout: Duration::from_secs(args.timeout),
        watch: args.watch,
        cancel: cancel.clone(),
        fakes: AtomicBool::new(false),
    });
    let watched = root.to_path_buf();
    let stop = Arc::new(Stop::new(
        cancel.clone(),
        move || tmpfs_usage(&watched),
        TMPFS_LIMIT,
    ));
    let scheduler = Arc::new(Mutex::new(Scheduler::new(
        plan.tests.len(),
        args.repeat,
        retry,
    )));
    let phase_of = |test: &(usize, String)| plan.suites.get(test.0).map(Suite::phase);
    let before: Vec<usize> = (0..plan.tests.len())
        .filter(|&i| plan.tests.get(i).and_then(phase_of) == Some(Phase::WithoutFakes))
        .collect();
    let after: Vec<usize> = (0..plan.tests.len())
        .filter(|i| !before.contains(i))
        .collect();
    let pool = sessions.names.clone();
    let lock = |scheduler: &Arc<Mutex<Scheduler>>| {
        scheduler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .enqueue(&before);
    };
    lock(&scheduler);
    drain(&runner, &scheduler, &pool, &stop, false).await;
    if !after.is_empty() && !stop.stopped() {
        sessions.fakes().await?;
        runner
            .fakes
            .store(true, std::sync::atomic::Ordering::Relaxed);
        scheduler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .enqueue(&after);
        drain(&runner, &scheduler, &pool, &stop, false).await;
    }
    let alone = scheduler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .has_alone();
    if alone && !stop.stopped() {
        say("running the tests that missed a timing budget under load, one at a time");
        drain(&runner, &scheduler, &pool, &stop, true).await;
    }
    let scheduler = scheduler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let listed: Vec<(String, String)> = plan
        .tests
        .iter()
        .map(|(suite, name)| {
            (
                plan.suites
                    .get(*suite)
                    .map(|suite| suite.id.clone())
                    .unwrap_or_default(),
                name.clone(),
            )
        })
        .collect();
    let mut report = Report::new(&listed, scheduler.attempts(), scheduler.retry());
    report.sessions = args.sessions();
    report.compositor = format!("{:?}", args.compositor).to_lowercase();
    report.load = args.load;
    report.wall_secs = started.elapsed().as_secs_f64();
    report.stopped = if cancel.is_cancelled() {
        Some("interrupted".to_owned())
    } else {
        stop.full()
            .map(|percent| format!("the runtime tmpfs is {percent} % full"))
    };
    if let Some(why) = &report.stopped {
        say(why);
    }
    Ok(report)
}

/// Whether the test `name` runs: it contains a word of `filter`, or there is none, and no word of
/// `skip`.
fn selected(name: &str, filter: &[String], skip: &[String]) -> bool {
    let has = |words: &[String]| words.iter().any(|word| name.contains(word.as_str()));
    (filter.is_empty() || has(filter)) && !has(skip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watching_is_one_session_and_excludes_what_repeats() {
        let parse = |words: &[&str]| {
            Args::try_parse_from(["e2e-run"].into_iter().chain(words.iter().copied()))
        };
        let watch = parse(&["--watch", "a_test"]).expect("watch");
        assert!(watch.watch && watch.sessions() == 1);
        assert_eq!(
            parse(&["a_test"]).expect("plain").sessions(),
            DEFAULT_SESSIONS
        );
        for other in [["--repeat", "2"], ["--load", "2"], ["--bins", "f"]] {
            let words = ["--watch", other[0], other[1]];
            assert!(parse(&words).is_err(), "{other:?}");
        }
        // more than one session is refused where it is run, since -j has a default of its own
        assert_eq!(
            parse(&["--watch", "-j", "3"]).expect("parsed").sessions(),
            3
        );
    }

    #[test]
    fn a_skipped_word_leaves_a_test_out_whatever_the_filter() {
        let words = |list: &[&str]| {
            list.iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>()
        };
        assert!(selected("a_libappindicator_item", &[], &[]));
        assert!(!selected(
            "a_libappindicator_item",
            &[],
            &words(&["a_libappindicator"])
        ));
        assert!(!selected(
            "a_libappindicator_item",
            &words(&["item"]),
            &words(&["libapp"])
        ));
        assert!(selected("the_dock", &words(&["dock"]), &words(&["libapp"])));
        assert!(!selected("the_dock", &words(&["clock"]), &[]));
    }
}
