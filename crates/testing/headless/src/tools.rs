//! What runs inside a started session: commands, fakes, the walk tools, input, screenshots and
//! the held keyboard.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::compositor::is_socket;
use crate::error::Error;
use crate::lifecycle::{TICKS, background, wait_until, which};
use crate::procs::{alive, missing_or_io, nap, terminate};
use crate::session::Session;

/// A process the session runs in the background, with its log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Background {
    pub pid: u32,
    pub log: PathBuf,
    /// What the process said when it was ready, for the fakes.
    pub ready: Option<String>,
}

/// When a background process counts as ready: a line in its log.
#[derive(Clone, Copy, Debug)]
enum Ready<'a> {
    /// Any line.
    Any,
    Prefix(&'a str),
    Contains(&'a str),
}

impl Ready<'_> {
    fn met(self, log: &str) -> bool {
        match self {
            Self::Any => log.lines().next().is_some(),
            Self::Prefix(prefix) => log.lines().any(|line| line.starts_with(prefix)),
            Self::Contains(text) => log.contains(text),
        }
    }
}

/// The tools the walks start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Walk {
    /// `examples/lock-shell` on a config directory.
    LockShell,
    /// A client that takes the keyboard.
    Grab,
}

impl Walk {
    /// The program, and so the process name `--stop` looks for.
    pub fn program(self) -> &'static str {
        match self {
            Self::LockShell => "lock-shell",
            Self::Grab => "headless-grab",
        }
    }

    /// The variable that names the binary.
    pub fn variable(self) -> &'static str {
        match self {
            Self::LockShell => "HEADLESS_LOCK_SHELL_BIN",
            Self::Grab => "HEADLESS_GRAB_BIN",
        }
    }
}

/// What the held keyboard did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Held {
    Started,
    AlreadyHeld,
}

/// Runs `command` with its output in `log`, until it prints what `ready` asks for.
fn background_until_ready(
    mut command: Command,
    log: &Path,
    ready: Ready<'_>,
    what: &str,
    not_ready: &str,
) -> Result<Background, Error> {
    let child = background(&mut command, log)?;
    let read = || fs::read_to_string(log).unwrap_or_default();
    wait_until(
        None,
        TICKS,
        || ready.met(&read()),
        || !child.exited(),
        || Error::Exited {
            what: what.to_owned(),
            log: log.to_path_buf(),
            output: read(),
        },
        || Error::TimedOut {
            message: not_ready.to_owned(),
            log: log.to_path_buf(),
        },
    )?;
    Ok(Background {
        pid: child.pid,
        log: log.to_path_buf(),
        ready: None,
    })
}

impl Session {
    /// The fake services, in the background until [`stop_fakes`](Self::stop_fakes): `scenario` is
    /// a TOML file (the laptop at home without), `program` the binary (`HEADLESS_FAKES_BIN`, else
    /// `headless-fakes` on the path). Waits until they own their names.
    pub fn fakes(
        &self,
        scenario: Option<&Path>,
        program: Option<&Path>,
    ) -> Result<Background, Error> {
        self.fakes_with(scenario, program, &[])
    }

    /// [`fakes`](Self::fakes) with more variables in the fakes' environment, such as
    /// `HEADLESS_FAKES_STILL=1`.
    pub fn fakes_with(
        &self,
        scenario: Option<&Path>,
        program: Option<&Path>,
        env: &[(&str, &str)],
    ) -> Result<Background, Error> {
        let program = program
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("HEADLESS_FAKES_BIN").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("headless-fakes"));
        let log = self.dir().join("log/headless-fakes.log");
        let mut command = self.command(&program)?;
        command.args(scenario).envs(env.iter().copied());
        let mut started = background_until_ready(
            command,
            &log,
            Ready::Contains("fakes ready"),
            "headless-fakes",
            "the fakes weren't ready within 10 s",
        )?;
        started.ready = fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .find_map(|line| {
                line.rsplit_once("fakes ready fakes=")
                    .map(|(_, rest)| format!("ready: {rest}"))
            });
        Ok(started)
    }

    /// Ends the fake services and nothing else of the session.
    pub fn stop_fakes(&self) {
        self.stop_named("headless-fakes");
    }

    /// Ends the session's processes that run the program called `name`, by PID; how many it found.
    pub fn stop_named(&self, name: &str) -> usize {
        let found = self.procs.named(self.dir(), name).len();
        terminate(|| self.procs.named(self.dir(), name));
        found
    }

    /// Whether `program` is a file, or is on the session's path or the caller's.
    fn finds(&self, program: &Path) -> bool {
        if program.components().count() > 1 {
            return program.is_file();
        }
        self.path()
            .and_then(|path| std::env::split_paths(&path).find(|dir| dir.join(program).is_file()))
            .is_some()
            || which(&program.to_string_lossy()).is_some()
    }

    /// A read-only VNC view of the session's outputs, for a person to watch it: `wayvnc` in the
    /// session, with its input off, on a unix socket in the runtime directory, which only the
    /// session's user can enter. Returns the socket, which the session's `stop` leaves with the
    /// rest; a second call while the view runs returns the same one.
    pub fn watch(&self) -> Result<PathBuf, Error> {
        let socket = self.dir().join("runtime").join("vnc.sock");
        if !self.procs.named(self.dir(), "wayvnc").is_empty() && is_socket(&socket) {
            return Ok(socket);
        }
        if !self.finds(Path::new("wayvnc")) {
            return Err(Error::MissingTool(
                "no wayvnc: it is in the dev shell and in the headless package".to_owned(),
            ));
        }
        let log = self.dir().join("log/wayvnc.log");
        drop(fs::remove_file(&socket));
        let mut command = self.command("wayvnc")?;
        command
            .args(["--disable-input", "--unix-socket"])
            .arg(&socket);
        let child = background(&mut command, &log)?;
        wait_until(
            None,
            TICKS,
            || is_socket(&socket),
            || !child.exited(),
            || Error::Exited {
                what: "wayvnc".to_owned(),
                log: log.clone(),
                output: fs::read_to_string(&log).unwrap_or_default(),
            },
            || Error::TimedOut {
                message: "wayvnc did not listen within 10 s".to_owned(),
                log: log.clone(),
            },
        )?;
        Ok(socket)
    }

    /// Starts a walk tool in the background and waits until it is ready. The program is named by
    /// the tool's variable, else found on the path.
    pub fn walk(&self, tool: Walk, args: &[OsString]) -> Result<Background, Error> {
        let program = std::env::var_os(tool.variable())
            .filter(|value| !value.is_empty())
            .map_or_else(|| PathBuf::from(tool.program()), PathBuf::from);
        let found = self.finds(&program);
        if !found {
            return Err(Error::MissingTool(format!(
                "no {}: build it (cargo build -p lock-shell -p atria-lock-pam --features test-confdir) and put it on the path or name it in {}",
                program.display(),
                tool.variable()
            )));
        }
        let log = self
            .dir()
            .join("log")
            .join(format!("{}.log", tool.program()));
        let mut command = self.command(&program)?;
        command.args(args);
        // the log is empty before the tool writes to it
        drop(fs::File::create(&log));
        let ready = match tool {
            Walk::LockShell => Ready::Any,
            Walk::Grab => Ready::Prefix("grabbing"),
        };
        background_until_ready(
            command,
            &log,
            ready,
            tool.program(),
            &format!("{} wasn't ready within 10 s", tool.program()),
        )
    }

    /// The command that makes the session's virtual input, which goes through the held keyboard
    /// while there is one.
    pub fn input_command(&self, steps: &[OsString]) -> Result<Command, Error> {
        let mut command = self.command("headless-input")?;
        // a held keyboard takes the steps itself, so the seat's active keyboard never changes
        // under a walk
        if steps.first().map(OsString::as_os_str) != Some(OsStr::new("serve"))
            && self.keyboard_held()
        {
            command.arg("--via").arg(self.dir().join("keyboard.sock"));
        }
        command.args(steps);
        Ok(command)
    }

    fn keyboard_held(&self) -> bool {
        is_socket(&self.dir().join("keyboard.sock")) && self.keyboard_pid().is_some_and(alive)
    }

    fn keyboard_pid(&self) -> Option<u32> {
        fs::read_to_string(self.dir().join("keyboard.pid"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// A seat keyboard for as long as it is held: `headless input` removes its device when it
    /// ends, and a seat without a keyboard sends `leave` to every surface, which a walk reads as a
    /// bug. While it is held, `input` types through it.
    pub fn keyboard_hold(&self) -> Result<Held, Error> {
        let kind = self.compositor().ok_or_else(|| Error::NotRunning {
            name: self.name().to_owned(),
        })?;
        if self.keyboard_pid().is_some_and(alive) {
            return Ok(Held::AlreadyHeld);
        }
        let socket = self.dir().join("keyboard.sock");
        let log = self.dir().join("log/keyboard.log");
        drop(fs::remove_file(&socket));
        let mut command = self.command("headless-input")?;
        command.arg("serve").arg(&socket);
        let child = background(&mut command, &log)?;
        let pidfile = self.dir().join("keyboard.pid");
        fs::write(&pidfile, format!("{}\n", child.pid))
            .map_err(|error| Error::io(pidfile.display().to_string(), error))?;
        wait_until(
            None,
            TICKS,
            || is_socket(&socket) && kind.seat_has_keyboard(self),
            || !child.exited(),
            || Error::Exited {
                what: "the keyboard process".into(),
                log: log.clone(),
                output: fs::read_to_string(&log).unwrap_or_default(),
            },
            || Error::TimedOut {
                message: "no keyboard on the seat within 10 s".into(),
                log: log.clone(),
            },
        )?;
        Ok(Held::Started)
    }

    /// Removes the held keyboard.
    pub fn keyboard_release(&self) {
        if let Some(pid) = self.keyboard_pid() {
            // the process group: the keyboard process and what it started
            if let Some(pid) = i32::try_from(pid)
                .ok()
                .and_then(rustix::process::Pid::from_raw)
            {
                rustix::process::kill_process_group(pid, rustix::process::Signal::TERM)
                    .unwrap_or_default();
            }
        }
        drop(fs::remove_file(self.dir().join("keyboard.pid")));
        drop(fs::remove_file(self.dir().join("keyboard.sock")));
    }

    /// A screenshot of all outputs, or of a region (`"X,Y WxH"`, logical coordinates), after
    /// `wait`.
    pub fn shot(&self, file: &Path, region: Option<&str>, wait: Duration) -> Result<(), Error> {
        let mut command = self.command("grim")?;
        nap(wait);
        if let Some(region) = region {
            command.args(["-g", region]);
        }
        command.arg(file);
        let status = command
            .status()
            .map_err(|error| missing_or_io("grim", error))?;
        if status.success() {
            Ok(())
        } else {
            Err(Error::invalid(format!("grim failed: {status}")))
        }
    }

    /// Starts `argv` in the background; its log is `log/<program>.log`, the program being the
    /// first word that is not `env` or an assignment.
    pub fn spawn(&self, words: &[OsString]) -> Result<Background, Error> {
        let (program, args) = words
            .split_first()
            .ok_or_else(|| Error::invalid("spawn: no command"))?;
        let log = self.dir().join("log").join(spawn_log_name(words));
        let mut command = self.command(program)?;
        command.args(args);
        let child = background(&mut command, &log)?;
        Ok(Background {
            pid: child.pid,
            log,
            ready: None,
        })
    }

    /// The text of `headless status`.
    pub fn status(&self) -> Result<String, Error> {
        let Some(kind) = self.compositor().filter(|_| self.running()) else {
            return Ok(format!("{}: not running", self.name()));
        };
        let mut text = format!("{}: running in {}\n", self.name(), self.dir().display());
        text.push_str(&fs::read_to_string(self.dir().join("env")).unwrap_or_default());
        for line in kind.outputs(self) {
            text.push_str(&line);
            text.push('\n');
        }
        Ok(format!(
            "{text}processes: {}, logs in {}/log",
            self.pids().len(),
            self.dir().display()
        ))
    }
}

/// The log of a spawned command: named after the program past `env` and its assignments.
fn spawn_log_name(argv: &[OsString]) -> String {
    for word in argv {
        let text = word.to_string_lossy();
        if text == "env" || text.contains('=') {
            continue;
        }
        let base = Path::new(&*text).file_name().map_or_else(
            || text.to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        return format!("{base}.log");
    }
    "spawn.log".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_spawned_command_logs_under_its_programs_name() {
        assert_eq!(spawn_log_name(&words(&["foot", "-e", "sh"])), "foot.log");
        assert_eq!(spawn_log_name(&words(&["/usr/bin/foot"])), "foot.log");
        assert_eq!(
            spawn_log_name(&words(&["env", "A=1", "-u", "B", "foot"])),
            "-u.log"
        );
        assert_eq!(spawn_log_name(&words(&["env", "A=1", "foot"])), "foot.log");
        assert_eq!(spawn_log_name(&words(&["env", "A=1"])), "spawn.log");
        assert_eq!(spawn_log_name(&[]), "spawn.log");
    }

    #[test]
    fn a_tool_is_ready_by_a_line_of_its_log() {
        assert!(!Ready::Any.met(""));
        assert!(Ready::Any.met("x\n"));
        assert!(Ready::Prefix("grabbing").met("noise\ngrabbing the keyboard\n"));
        assert!(!Ready::Prefix("grabbing").met("not grabbing\n"));
        assert!(Ready::Contains("fakes ready").met("2026 INFO fakes ready fakes=a,b\n"));
        assert!(!Ready::Contains("fakes ready").met("starting\n"));
    }

    #[test]
    fn a_walk_tool_names_its_binary_variable() {
        assert_eq!(Walk::LockShell.variable(), "HEADLESS_LOCK_SHELL_BIN");
        assert_eq!(Walk::Grab.variable(), "HEADLESS_GRAB_BIN");
        assert_eq!(Walk::Grab.program(), "headless-grab");
    }

    #[test]
    fn a_session_that_does_not_run_says_so() {
        let root = tempfile::tempdir().expect("tempdir");
        let session = Session::new(root.path(), "t").expect("session");
        assert_eq!(session.status().expect("status"), "t: not running");
        assert!(matches!(
            session.keyboard_hold(),
            Err(Error::NotRunning { .. })
        ));
        assert!(matches!(
            session.fakes(None, None),
            Err(Error::NotRunning { .. })
        ));
        assert!(matches!(
            session.spawn(&words(&["foot"])),
            Err(Error::NotRunning { .. })
        ));
        assert!(matches!(session.spawn(&[]), Err(Error::Invalid(_))));
    }
}
