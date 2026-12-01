//! The session's processes: found by the marker in their environment, stopped by PID.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process};

use crate::error::Error;

/// The variable every process of a session carries, with the session's directory as its value.
pub(crate) const MARKER: &str = "ATRIA_TEST_HEADLESS";
/// The compositors of a nested session (the sandbox, labwc, Hyprland or niri) carry this too; `stop`
/// ends them last.
const COMPOSITOR: &[u8] = b"ATRIA_TEST_COMPOSITOR=1";
/// How long a process gets to end after SIGTERM.
const GRACE: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(100);

/// A `/proc`, or a copy of its shape a test builds.
#[derive(Clone, Debug)]
pub(crate) struct Procs {
    root: PathBuf,
}

impl Procs {
    pub(crate) fn system() -> Self {
        Self::at("/proc")
    }

    pub(crate) fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Every process whose `ATRIA_TEST_HEADLESS` is set, with its value, except this one. Other
    /// users' processes and ones gone by now can't be read and are left out.
    pub(crate) fn marked(&self) -> Vec<(u32, PathBuf)> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let own = std::process::id();
        let mut found = Vec::new();
        for entry in entries.flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if pid == own {
                continue;
            }
            let Ok(environ) = fs::read(entry.path().join("environ")) else {
                continue;
            };
            let prefix = format!("{MARKER}=");
            if let Some(value) = environ
                .split(|&byte| byte == 0)
                .find_map(|var| var.strip_prefix(prefix.as_bytes()))
            {
                found.push((pid, PathBuf::from(OsStr::from_bytes(value))));
            }
        }
        found.sort();
        found
    }

    /// The processes that carry `dir` as their marker.
    pub(crate) fn of(&self, dir: &Path) -> Vec<u32> {
        self.marked()
            .into_iter()
            .filter(|(_, marker)| marker == dir)
            .map(|(pid, _)| pid)
            .collect()
    }

    pub(crate) fn comm(&self, pid: u32) -> Option<String> {
        fs::read_to_string(self.root.join(pid.to_string()).join("comm"))
            .ok()
            .map(|comm| comm.trim_end().to_owned())
    }

    fn is_compositor(&self, pid: u32) -> bool {
        fs::read(self.root.join(pid.to_string()).join("environ")).is_ok_and(|environ| {
            environ
                .split(|&byte| byte == 0)
                .any(|var| var == COMPOSITOR)
        })
    }

    /// What the session started apart from the compositor and what its clients talk through.
    pub(crate) fn clients(&self, dir: &Path) -> Vec<u32> {
        self.of(dir)
            .into_iter()
            .filter(|&pid| {
                !matches!(
                    self.comm(pid).as_deref(),
                    Some("sway" | "pipewire" | "dbus-daemon")
                ) && !self.is_compositor(pid)
            })
            .collect()
    }

    /// The first word of the process's command line.
    fn argv0(&self, pid: u32) -> Vec<u8> {
        fs::read(self.root.join(pid.to_string()).join("cmdline"))
            .unwrap_or_default()
            .split(|&byte| byte == 0)
            .next()
            .unwrap_or_default()
            .to_vec()
    }

    /// The processes of the session that run the program called `name`.
    pub(crate) fn named(&self, dir: &Path, name: &str) -> Vec<u32> {
        self.of(dir)
            .into_iter()
            .filter(|&pid| is_program(self.comm(pid).as_deref(), &self.argv0(pid), name))
            .collect()
    }
}

/// Whether a process called `comm`, started as `argv0`, runs the program `name`. A wrapped program
/// (nixpkgs' `makeWrapper`) runs as `.name-wrapped`, whose comm is cut to 15 bytes, but keeps its
/// own name as `argv0`.
fn is_program(comm: Option<&str>, argv0: &[u8], name: &str) -> bool {
    comm == Some(name) || Path::new(OsStr::from_bytes(argv0)).file_name() == Some(OsStr::new(name))
}

/// SIGTERM what `list` names, wait up to 5 s for it to end, then SIGKILL what is left. The
/// list is read again before the SIGKILL, so a PID that was reused in between is never
/// signalled: it has no marker.
pub(crate) fn terminate(list: impl Fn() -> Vec<u32>) {
    let pids = list();
    if pids.is_empty() {
        return;
    }
    for pid in pids {
        signal(pid, Signal::TERM);
    }
    let mut waited = Duration::ZERO;
    while !list().is_empty() && waited < GRACE {
        nap(STEP);
        waited += STEP;
    }
    for pid in list() {
        signal(pid, Signal::KILL);
    }
}

/// Waits for a process or a socket that makes no event to wait on, as a poll does.
#[expect(
    clippy::disallowed_methods,
    reason = "a session polls the files and processes it started: no event announces them"
)]
pub(crate) fn nap(duration: Duration) {
    thread::sleep(duration);
}

/// Sends a signal; a process that is gone is no error.
pub(crate) fn signal(pid: u32, signal: Signal) {
    if let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
        kill_process(pid, signal).unwrap_or_default();
    }
}

/// Whether the process exists (signal 0).
pub(crate) fn alive(pid: u32) -> bool {
    i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .is_some_and(|pid| rustix::process::test_kill_process(pid).is_ok())
}

/// A process started in the background. Its exit is waited for on a thread of its own, so it never
/// stays a zombie and `exited` is true as soon as it ends.
#[derive(Clone, Debug)]
pub(crate) struct Spawned {
    pub(crate) pid: u32,
    exited: Arc<AtomicBool>,
}

impl Spawned {
    pub(crate) fn exited(&self) -> bool {
        self.exited.load(Ordering::Relaxed)
    }
}

/// Starts `command`; a program that is not found is a [`Error::MissingTool`].
pub(crate) fn spawn(command: &mut Command) -> Result<Spawned, Error> {
    let program = command.get_program().to_string_lossy().into_owned();
    let child = command
        .spawn()
        .map_err(|error| missing_or_io(&program, error))?;
    Ok(reap(child))
}

pub(crate) fn missing_or_io(program: &str, error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::NotFound {
        Error::MissingTool(format!("no {program} on the PATH"))
    } else {
        Error::io(format!("starting {program}"), error)
    }
}

fn reap(mut child: Child) -> Spawned {
    let pid = child.id();
    let exited = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&exited);
    thread::spawn(move || {
        drop(child.wait());
        flag.store(true, Ordering::Relaxed);
    });
    Spawned { pid, exited }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake `/proc` with a process per `(pid, comm, environ)`.
    fn fake(entries: &[(u32, &str, &[&str])]) -> (tempfile::TempDir, Procs) {
        let root = tempfile::tempdir().expect("tempdir");
        for (pid, comm, environ) in entries {
            let dir = root.path().join(pid.to_string());
            fs::create_dir(&dir).expect("mkdir");
            fs::write(dir.join("comm"), format!("{comm}\n")).expect("comm");
            let mut bytes = Vec::new();
            for var in *environ {
                bytes.extend_from_slice(var.as_bytes());
                bytes.push(0);
            }
            fs::write(dir.join("environ"), bytes).expect("environ");
        }
        fs::create_dir(root.path().join("self")).expect("self");
        fs::write(root.path().join("version"), "x").expect("version");
        let procs = Procs::at(root.path());
        (root, procs)
    }

    #[test]
    fn the_marker_names_the_processes_of_a_session() {
        let (_root, procs) = fake(&[
            (10, "sway", &["A=1", "ATRIA_TEST_HEADLESS=/r/a"]),
            (11, "foot", &["ATRIA_TEST_HEADLESS=/r/a", "B=2"]),
            (12, "foot", &["ATRIA_TEST_HEADLESS=/r/ab"]),
            (13, "bash", &["PATH=/bin"]),
            (14, "foot", &["XATRIA_TEST_HEADLESS=/r/a"]),
        ]);
        assert_eq!(procs.of(Path::new("/r/a")), [10, 11]);
        assert_eq!(procs.of(Path::new("/r/ab")), [12]);
        assert_eq!(procs.of(Path::new("/r")), Vec::<u32>::new());
    }

    #[test]
    fn clients_leave_out_the_compositor_the_buses_and_the_audio_server() {
        let (_root, procs) = fake(&[
            (10, "sway", &["ATRIA_TEST_HEADLESS=/r/a"]),
            (11, "pipewire", &["ATRIA_TEST_HEADLESS=/r/a"]),
            (12, "dbus-daemon", &["ATRIA_TEST_HEADLESS=/r/a"]),
            (
                13,
                "labwc",
                &["ATRIA_TEST_HEADLESS=/r/a", "ATRIA_TEST_COMPOSITOR=1"],
            ),
            (14, "headless-fakes", &["ATRIA_TEST_HEADLESS=/r/a"]),
            (15, "atria", &["ATRIA_TEST_HEADLESS=/r/a"]),
        ]);
        assert_eq!(procs.clients(Path::new("/r/a")), [14, 15]);
        assert_eq!(procs.named(Path::new("/r/a"), "headless-fakes"), [14]);
    }

    #[test]
    fn a_program_matches_by_its_comm_or_by_the_name_it_was_started_as() {
        let wrapped = b"/nix/store/x/bin/lock-shell".as_slice();
        assert!(is_program(Some("lock-shell"), b"lock-shell", "lock-shell"));
        // the wrapper's exec keeps the name, the comm is `.lock-shell-wra`
        assert!(is_program(Some(".lock-shell-wra"), wrapped, "lock-shell"));
        assert!(is_program(Some("sh"), b"", "sh"));
        assert!(!is_program(
            Some("lock-shell2"),
            b"lock-shell2",
            "lock-shell"
        ));
        assert!(!is_program(
            Some("lock"),
            b"/bin/not-lock-shell",
            "lock-shell"
        ));
        assert!(!is_program(None, b"", "lock-shell"));
    }

    #[test]
    fn named_reads_the_command_line_of_a_wrapped_program() {
        let (root, procs) = fake(&[
            (10, ".lock-shell-wra", &["ATRIA_TEST_HEADLESS=/r/a"]),
            (11, ".lock-shell-wra", &["ATRIA_TEST_HEADLESS=/r/a"]),
            (12, ".lock-shell-wra", &["ATRIA_TEST_HEADLESS=/r/b"]),
        ]);
        fs::write(root.path().join("10/cmdline"), b"/bin/lock-shell\0/cfg\0").expect("cmdline");
        fs::write(root.path().join("11/cmdline"), b"/bin/other\0").expect("cmdline");
        fs::write(root.path().join("12/cmdline"), b"lock-shell\0").expect("cmdline");
        assert_eq!(procs.named(Path::new("/r/a"), "lock-shell"), [10]);
    }

    #[test]
    fn a_process_that_cannot_be_read_is_not_listed() {
        let (root, procs) = fake(&[(10, "sway", &["ATRIA_TEST_HEADLESS=/r/a"])]);
        fs::create_dir(root.path().join("11")).expect("mkdir");
        assert_eq!(procs.marked(), [(10, PathBuf::from("/r/a"))]);
    }

    #[test]
    fn terminate_ends_what_the_list_names_by_pid() {
        let mut child = Command::new("sleep").arg("30").spawn().expect("sleep");
        let pid = child.id();
        // a zombie has no environ, so a real list would drop it: the test's list drops it the same way
        let list = move || {
            let zombie = fs::read_to_string(format!("/proc/{pid}/stat"))
                .is_ok_and(|stat| stat.contains(") Z "));
            if alive(pid) && !zombie {
                vec![pid]
            } else {
                Vec::new()
            }
        };
        terminate(list);
        let status = child.wait().expect("wait");
        assert!(!status.success());
    }
}
