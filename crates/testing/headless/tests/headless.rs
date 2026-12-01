//! The session in a real sway: each subcommand's library call, and that nothing is left behind
//! when a start fails or is interrupted or a client was killed. They start sessions of their own,
//! under a directory of their own, and need `sway`, `dbus-daemon`, `pipewire`, `grim`, `swaymsg`
//! and the tools of the headless crates on the path or beside this crate's binary.

#![expect(
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::disallowed_methods,
    reason = "a test fails by panicking on what it did not expect, and polls what no event announces"
)]

use std::assert_matches;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use atria_headless::{Background, Compositor, Error, Held, Session, StartOptions, State};

/// Where the session's tools are: on the `PATH` where the caller put them (the flake's e2e check),
/// else beside this crate's binary (a checkout's target directory).
fn tool_dirs() -> Vec<PathBuf> {
    let on_path = std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|dir| dir.join("headless-input").is_file())
    });
    if on_path {
        return Vec::new();
    }
    Path::new(env!("CARGO_BIN_EXE_headless"))
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .collect()
}

/// A session that stops when it drops, whether the test ended or panicked: the processes of a
/// session outlive its directory, so the stop comes before the root goes.
struct Scoped {
    session: Session,
    root: tempfile::TempDir,
}

impl Scoped {
    fn root(&self) -> &Path {
        self.root.path()
    }

    /// The same session with `dirs` first on its tool path.
    fn with_tool_dirs(mut self, dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        self.session = self.session.clone().with_tool_dirs(dirs);
        self
    }
}

impl std::ops::Deref for Scoped {
    type Target = Session;

    fn deref(&self) -> &Session {
        &self.session
    }
}

impl Drop for Scoped {
    fn drop(&mut self) {
        // the fields drop after this, so the root is still there
        drop(self.session.stop());
    }
}

/// A session `name` under a fresh root, with the workspace's tools first on its path.
fn session(name: &str) -> Scoped {
    let root = tempfile::tempdir().expect("tempdir");
    let session = Session::new(root.path().join("atria-headless"), name)
        .expect("session")
        .with_tool_dirs(tool_dirs());
    Scoped { session, root }
}

fn words(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
    path
}

/// The directory the session's tools are looked up in, with `extra` first on the `PATH`.
fn path_with(extra: &Path) -> OsString {
    let mut dirs = vec![extra.to_path_buf()];
    dirs.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(dirs).expect("path")
}

fn png_size(file: &Path) -> (u32, u32) {
    let bytes = fs::read(file).expect("png");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let number = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes"));
    (number(16), number(20))
}

/// Asserts that `spawned` is among the session's processes. A process's environment reads empty
/// while it execs (`env` turning into its program), so this waits a moment.
fn assert_listed(session: &Session, spawned: &Background) {
    let listed = wait_for(Duration::from_secs(2), || {
        session.pids().contains(&spawned.pid)
    });
    assert!(
        listed,
        "not listed; its log: {:?}",
        fs::read_to_string(&spawned.log)
    );
}

fn wait_for(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < limit {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    done()
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn a_session_starts_runs_its_commands_and_stops() {
    let session = session("t");
    let root = session.root();
    assert!(!session.running());
    assert_matches!(session.command("true"), Err(Error::NotRunning { .. }));

    session.start(&StartOptions::default()).expect("start");
    assert!(session.running());
    assert_eq!(session.compositor(), Some(Compositor::Sway));
    assert_matches!(
        session.start(&StartOptions::default()),
        Err(Error::AlreadyRunning { .. })
    );

    // status: the display, the outputs and the processes
    let status = session.status().expect("status");
    let lines: Vec<&str> = status.lines().collect();
    assert!(lines[0].starts_with("t: running in "), "{status}");
    assert!(
        lines.iter().any(|line| line.starts_with("SWAYSOCK=")),
        "{status}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("WAYLAND_DISPLAY=wayland-1")),
        "{status}"
    );
    assert!(
        lines.contains(&"output HEADLESS-1: 1920x1080 logical at 0,0, scale 1.0"),
        "{status}"
    );
    assert!(
        lines
            .last()
            .is_some_and(|last| last.starts_with("processes: ")),
        "{status}"
    );

    // list: one running session
    let entries = session.list();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "t");
    assert_eq!(entries[0].state, State::Running);

    // run: the environment of the session, without the live desktop's
    let output = session
        .command("env")
        .expect("command")
        .env("JOURNAL_STREAM", "live")
        .output()
        .expect("env");
    let env = String::from_utf8_lossy(&output.stdout);
    let has = |line: String| env.lines().any(|candidate| candidate == line);
    assert!(has(format!(
        "ATRIA_TEST_HEADLESS={}",
        session.dir().display()
    )));
    assert!(has("XDG_CURRENT_DESKTOP=sway".to_owned()));
    assert!(has("WAYLAND_DISPLAY=wayland-1".to_owned()));
    assert!(has(format!(
        "XDG_RUNTIME_DIR={}/runtime",
        session.dir().display()
    )));

    // spawn: a log named after the program
    let spawned = session
        .spawn(&words(&["env", "A=1", "sleep", "30"]))
        .expect("spawn");
    assert!(spawned.log.ends_with("log/sleep.log"), "{:?}", spawned.log);
    assert_listed(&session, &spawned);

    // shot: the output's size
    let shot = root.join("shot.png");
    session.shot(&shot, None, Duration::ZERO).expect("shot");
    assert_eq!(png_size(&shot), (1920, 1080));
    let region = root.join("region.png");
    session
        .shot(&region, Some("10,20 100x50"), Duration::ZERO)
        .expect("shot");
    assert_eq!(png_size(&region), (100, 50));

    // keyboard and input: the held keyboard takes the steps
    assert_eq!(session.keyboard_hold().expect("hold"), Held::Started);
    assert_eq!(session.keyboard_hold().expect("hold"), Held::AlreadyHeld);
    let input = session
        .input_command(&words(&["key", "a", "move", "10", "10"]))
        .expect("input");
    assert!(input.get_args().any(|arg| arg == "--via"));
    assert!(input.status_ok());
    session.keyboard_release();
    let direct = session.input_command(&words(&["key", "a"])).expect("input");
    assert!(!direct.get_args().any(|arg| arg == "--via"));

    // fakes: ready, then stopped without touching the rest
    let fakes = start_fakes(&session);
    assert!(
        fakes
            .ready
            .as_deref()
            .is_some_and(|line| line.starts_with("ready: "))
    );
    session.stop_fakes();
    assert!(wait_for(Duration::from_secs(5), || !session
        .pids()
        .contains(&fakes.pid)));
    assert!(session.running());

    session.stop().expect("stop");
    assert_eq!(session.pids(), Vec::<u32>::new());
    assert!(!session.dir().join("runtime").exists());
    assert!(!session.dir().join("env").exists());
    assert!(session.dir().join("log/sway.log").exists());
    assert_eq!(session.list()[0].state, State::Stopped);
}

/// The fake services, with their log and the path in the panic when they do not come up.
fn start_fakes(session: &Session) -> Background {
    session.fakes(None, None).unwrap_or_else(|error| {
        let log = fs::read_to_string(session.dir().join("log/headless-fakes.log"));
        let path = std::env::var_os("PATH");
        panic!("fakes: {error:?}; its log: {log:?}; the path: {path:?}");
    })
}

trait StatusOk {
    fn status_ok(self) -> bool;
}

impl StatusOk for Command {
    fn status_ok(mut self) -> bool {
        self.status().is_ok_and(|status| status.success())
    }
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn a_killed_client_leaves_nothing_after_stop() {
    let session = session("t");
    session.start(&StartOptions::default()).expect("start");
    // a shell that started a child and died by SIGKILL: the child stays, with the marker
    let shell = session
        .spawn(&words(&[
            "sh",
            "-c",
            "sleep 300 & echo $! >\"$ATRIA_TEST_HEADLESS/child.pid\"; wait",
        ]))
        .expect("spawn");
    assert!(wait_for(Duration::from_secs(5), || session
        .dir()
        .join("child.pid")
        .exists()));
    let child: u32 = fs::read_to_string(session.dir().join("child.pid"))
        .expect("pid")
        .trim()
        .parse()
        .expect("number");
    Command::new("kill")
        .args(["-KILL", &shell.pid.to_string()])
        .status()
        .expect("kill");
    assert!(wait_for(Duration::from_secs(5), || !session
        .pids()
        .contains(&shell.pid)));
    assert!(session.pids().contains(&child));

    session.stop().expect("stop");
    assert!(session.pids().is_empty(), "{:?}", session.pids());
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn a_session_without_its_directory_is_listed_as_orphaned_and_stops_by_name() {
    let session = session("t");
    session.start(&StartOptions::default()).expect("start");
    let dir = session.dir().to_path_buf();
    // the directory is gone, the processes are not (what an interrupted cleanup leaves)
    fs::rename(&dir, dir.with_extension("moved")).expect("rename");
    let entries = session.list();
    assert!(
        entries
            .iter()
            .any(|entry| entry.name == "t" && entry.state == State::Orphaned),
        "{entries:?}"
    );
    session.stop().expect("stop");
    assert_eq!(session.pids(), Vec::<u32>::new());
    assert!(
        session
            .list()
            .iter()
            .all(|entry| entry.state != State::Orphaned)
    );
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn a_start_that_fails_part_way_leaves_nothing() {
    let session = session("t");
    let root = session.root();
    let fakes = root.join("bin");
    fs::create_dir(&fakes).expect("mkdir");
    // the buses and PipeWire are up by the time the compositor exits
    script(&fakes, "sway", "echo sway failed >&2; exit 1");
    let session = session.with_tool_dirs([fakes].into_iter().chain(tool_dirs()));
    let error = session
        .start(&StartOptions::default())
        .expect_err("sway exits");
    assert_matches!(error, Error::Exited { .. });
    assert!(error.to_string().starts_with("sway exited, see "));
    assert!(session.pids().is_empty(), "{:?}", session.pids());
    // the log stays for the diagnosis
    assert!(session.dir().join("log/sway.log").exists());
    assert!(!session.dir().join("runtime").exists());
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn a_start_that_never_comes_up_is_cancelled_by_its_flag() {
    let session = session("t");
    let root = session.root();
    let fakes = root.join("bin");
    fs::create_dir(&fakes).expect("mkdir");
    script(&fakes, "sway", "exec sleep 60");
    let session = session.with_tool_dirs([fakes].into_iter().chain(tool_dirs()));
    let flag = Arc::new(AtomicBool::new(false));
    let options = StartOptions {
        cancel: Some(Arc::clone(&flag)),
        ..StartOptions::default()
    };
    let canceller = std::thread::spawn({
        let flag = Arc::clone(&flag);
        move || {
            std::thread::sleep(Duration::from_millis(1500));
            flag.store(true, Ordering::Relaxed);
        }
    });
    let started = Instant::now();
    let error = session.start(&options).expect_err("cancelled");
    canceller.join().expect("join");
    assert_matches!(error, Error::Interrupted);
    assert!(started.elapsed() < Duration::from_secs(9));
    assert!(session.pids().is_empty(), "{:?}", session.pids());
}

/// The command `headless start` with a sway that never comes up, as a child process.
fn hanging_start(root: &Path) -> (Child, Session) {
    let bin = root.join("bin");
    fs::create_dir_all(&bin).expect("mkdir");
    script(&bin, "sway", "exec sleep 60");
    let runtime = root.join("runtime");
    fs::create_dir_all(&runtime).expect("mkdir");
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).expect("chmod");
    let child = Command::new(env!("CARGO_BIN_EXE_headless"))
        .args(["-n", "t", "start"])
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("PATH", path_with(&bin))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("headless");
    let session = Session::new(runtime.join("atria-headless"), "t").expect("session");
    (child, session)
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn a_start_interrupted_by_a_signal_leaves_nothing() {
    for signal in ["INT", "TERM"] {
        let root = tempfile::tempdir().expect("tempdir");
        let (mut child, session) = hanging_start(root.path());
        // the compositor has been started: its process carries the marker
        assert!(
            wait_for(Duration::from_secs(10), || !session.pids().is_empty()
                && session.dir().join("sway.pid").exists()),
            "the start did not begin"
        );
        Command::new("kill")
            .args([&format!("-{signal}"), &child.id().to_string()])
            .status()
            .expect("kill");
        let started = Instant::now();
        let status = child.wait().expect("wait");
        assert!(!status.success(), "{signal}: {status}");
        assert!(started.elapsed() < Duration::from_secs(10), "{signal}");
        assert!(session.pids().is_empty(), "{signal}: {:?}", session.pids());
    }
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn a_hyprland_start_that_fails_leaves_nothing() {
    let has_node = fs::read_dir("/dev/dri").is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
    });
    if !has_node
        || Command::new("unshare")
            .args(["--user", "--map-root-user", "true"])
            .status()
            .is_err()
    {
        return;
    }
    let session = session("t");
    let root = session.root();
    let bin = root.join("bin");
    fs::create_dir(&bin).expect("mkdir");
    // compositors that exit: the sandbox runs them, and its stack finds no socket
    let hyprland = script(&bin, "Hyprland", "exit 1");
    script(&bin, "hyprctl", "exit 1");
    let labwc = script(&bin, "labwc", "exit 1");
    // the binaries are read from the environment of this process: this test is the only one that sets them
    let error = {
        // SAFETY-free: a child process carries them instead
        let output = Command::new(env!("CARGO_BIN_EXE_headless"))
            .args(["-n", "t", "start", "--hyprland"])
            .env("XDG_RUNTIME_DIR", root)
            .env("ATRIA_HYPRLAND", &hyprland)
            .env("ATRIA_LABWC", &labwc)
            .env("PATH", path_with(&bin))
            .output()
            .expect("headless");
        assert!(!output.status.success());
        String::from_utf8_lossy(&output.stderr).into_owned()
    };
    assert!(error.contains("the sandbox exited, see "), "{error}");
    let started = Session::new(root.join("atria-headless"), "t").expect("session");
    assert!(started.pids().is_empty(), "{:?}", started.pids());
    // the short runtime directory went with it
    let short = fs::read_to_string(started.dir().join("short-runtime"));
    assert!(short.is_err(), "{short:?}");
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn a_niri_start_that_fails_leaves_nothing() {
    let has_node = fs::read_dir("/dev/dri").is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with("renderD"))
    });
    if !has_node
        || Command::new("unshare")
            .args(["--user", "--map-root-user", "true"])
            .status()
            .is_err()
    {
        return;
    }
    let session = session("t");
    let root = session.root();
    let bin = root.join("bin");
    fs::create_dir(&bin).expect("mkdir");
    // compositors that exit: the sandbox runs them, and its stack finds no socket
    let niri = script(&bin, "niri", "exit 1");
    let labwc = script(&bin, "labwc", "exit 1");
    let output = Command::new(env!("CARGO_BIN_EXE_headless"))
        .args(["-n", "t", "start", "--niri"])
        .env("XDG_RUNTIME_DIR", root)
        .env("ATRIA_NIRI", &niri)
        .env("ATRIA_LABWC", &labwc)
        .env("PATH", path_with(&bin))
        .output()
        .expect("headless");
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("the sandbox exited, see "), "{error}");
    let started = Session::new(root.join("atria-headless"), "t").expect("session");
    assert!(started.pids().is_empty(), "{:?}", started.pids());
    assert!(!started.dir().join("short-runtime").exists());
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn the_fakes_get_the_variables_they_are_given() {
    let session = session("t");
    let root = session.root();
    session.start(&StartOptions::default()).expect("start");
    let bin = root.join("bin");
    fs::create_dir(&bin).expect("mkdir");
    let fakes = script(
        &bin,
        "fake-fakes",
        "echo \"fakes ready fakes=still:$HEADLESS_FAKES_STILL\"; exec sleep 60",
    );
    let started = session
        .fakes_with(None, Some(&fakes), &[("HEADLESS_FAKES_STILL", "1")])
        .expect("fakes");
    assert_eq!(started.ready.as_deref(), Some("ready: still:1"));
    session.stop().expect("stop");
    assert_eq!(session.pids(), Vec::<u32>::new());
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn the_view_speaks_vnc_on_a_private_socket_and_ends_with_the_session() {
    use std::io::Read as _;
    use std::os::unix::net::UnixStream;

    let session = session("t");
    session.start(&StartOptions::default()).expect("start");
    let socket = session.watch().expect("watch");
    assert_eq!(socket, session.dir().join("runtime/vnc.sock"));
    // the directory's mode is the access control: only its owner enters it
    let mode = fs::metadata(session.dir().join("runtime"))
        .expect("runtime")
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0, "{mode:o}");
    // a second call finds the view that runs
    assert_eq!(session.watch().expect("watch again"), socket);
    let before = session.pids().len();

    let mut banner = [0_u8; 12];
    UnixStream::connect(&socket)
        .expect("connect")
        .read_exact(&mut banner)
        .expect("banner");
    let banner = String::from_utf8_lossy(&banner);
    assert!(
        banner.starts_with("RFB 003.00") && banner.ends_with('\n'),
        "{banner:?}"
    );
    assert_eq!(session.pids().len(), before);

    session.stop().expect("stop");
    assert_eq!(session.pids(), Vec::<u32>::new());
    assert!(!socket.exists());
}

#[test]
#[ignore = "end-to-end: starts sessions of its own (docs/testing.md)"]
fn a_stop_finds_a_wrapped_program_by_the_name_it_was_started_as() {
    let session = session("t");
    session.start(&StartOptions::default()).expect("start");
    // as nixpkgs' makeWrapper does: another program, run under the wrapper's name (its argv[0])
    // bash, not sleep: coreutils can be one program that picks its tool by argv[0]; the `:` keeps
    // bash from exec'ing sleep in its place
    let mut started = session
        .command("bash")
        .expect("command")
        .arg0("wrapped-tool")
        .args(["-c", "sleep 60; :"])
        .spawn()
        .expect("spawn");
    let pid = started.id();
    assert!(wait_for(Duration::from_secs(5), || {
        session.pids().contains(&pid)
    }));
    assert_eq!(session.stop_named("wrapped-tool"), 1);
    started.wait().expect("ended");
    assert!(!session.pids().contains(&pid));
    assert_eq!(session.stop_named("wrapped-tool"), 0);
}
