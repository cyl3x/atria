//! The sessions the pool runs in: the headless library starts, feeds and stops them, and this
//! module owns the directories they leave, which it removes only under its own prefix.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use atria_headless::{Compositor, Session, StartOptions};
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::Error;
use crate::pool::{Exec, evidence_dir};
use crate::sched::{Attempt, Job};
use crate::suites::Suite;

/// The failure a test prints when a timing budget is missed (`Shell::budget`).
const OVER_BUDGET: &str = ": over budget";

/// The session names of one run: `PREFIX-0`, `PREFIX-1`, …, where the prefix carries the run's PID.
pub fn names(prefix: &str, count: usize) -> Vec<String> {
    (0..count).map(|i| format!("{prefix}-{i}")).collect()
}

/// Whether `dir` is a session directory of the run `prefix`: a plain directory directly under
/// `root` whose name is the prefix, a dash and more, and not a link to somewhere else.
pub fn is_ours(root: &Path, dir: &Path, prefix: &str) -> bool {
    let Some(name) = dir.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    !prefix.is_empty()
        && dir.parent() == Some(root)
        && name
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('-'))
            .is_some_and(|rest| {
                !rest.is_empty()
                    && rest
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            })
        && fs::symlink_metadata(dir).is_ok_and(|meta| meta.is_dir())
}

/// Removes every session directory of the run `prefix` under `root`, and nothing else.
pub fn remove_dirs(root: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if is_ours(root, &dir, prefix) && fs::remove_dir_all(&dir).is_ok() {
            removed.push(dir);
        }
    }
    removed
}

#[derive(Debug)]
pub struct Sessions {
    /// `$XDG_RUNTIME_DIR/atria-headless`
    pub root: PathBuf,
    pub prefix: String,
    pub names: Vec<String>,
    pub hyprland: bool,
    /// The target's `debug` directory, first on the tests' `PATH`; none for prebuilt suites.
    pub bin: Option<PathBuf>,
    /// The fakes binary of the target; unset, the library finds `headless-fakes` itself.
    pub fakes_bin: Option<PathBuf>,
    /// Set on a signal: a start in progress ends what it began.
    pub interrupt: Arc<AtomicBool>,
}

/// Runs blocking work of the library off the runner's thread.
#[expect(
    clippy::disallowed_methods,
    reason = "the runner is a tool: no shell counts its blocking jobs"
)]
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Error::new(error.to_string()))
}

impl Sessions {
    /// The session `name`, with the target's binaries first on its path.
    pub fn session(&self, name: &str) -> Result<Session, Error> {
        Ok(Session::new(&self.root, name)
            .map_err(|error| Error::new(error.to_string()))?
            .with_tool_dirs(self.bin.clone()))
    }

    async fn start_one(&self, name: &str) -> Result<(), Error> {
        let session = self.session(name)?;
        let options = StartOptions {
            compositor: if self.hyprland {
                Compositor::Hyprland
            } else {
                Compositor::Sway
            },
            cancel: Some(Arc::clone(&self.interrupt)),
            ..StartOptions::default()
        };
        blocking(move || session.start(&options))
            .await?
            .map(drop)
            .map_err(|error| Error::new(format!("starting {name}: {error}")))
    }

    async fn fakes_one(&self, name: &str) -> Result<(), Error> {
        let session = self.session(name)?;
        let program = self.fakes_bin.clone();
        blocking(move || session.fakes(None, program.as_deref()))
            .await?
            .map(drop)
            .map_err(|error| Error::new(format!("starting the fakes of {name}: {error}")))
    }

    async fn stop_one(&self, name: &str) -> Result<(), Error> {
        let session = self.session(name)?;
        blocking(move || session.stop())
            .await?
            .map_err(|error| Error::new(format!("stopping {name}: {error}")))
    }

    async fn all<F, Fut>(self: &Arc<Self>, step: F) -> Result<(), Error>
    where
        F: Fn(Arc<Self>, String) -> Fut,
        Fut: Future<Output = Result<(), Error>> + Send + 'static,
    {
        let mut tasks = JoinSet::new();
        for name in &self.names {
            tasks.spawn(step(Arc::clone(self), name.clone()));
        }
        let mut first = None;
        while let Some(done) = tasks.join_next().await {
            let result = done.unwrap_or_else(|error| Err(Error::new(error.to_string())));
            if let Err(error) = result {
                first.get_or_insert(error);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Starts every session, at once.
    pub async fn start(self: &Arc<Self>) -> Result<(), Error> {
        self.all(|sessions, name| async move { sessions.start_one(&name).await })
            .await
    }

    /// Starts the fakes in every session.
    pub async fn fakes(self: &Arc<Self>) -> Result<(), Error> {
        self.all(|sessions, name| async move { sessions.fakes_one(&name).await })
            .await
    }

    /// Stops every session; one that was never started stops at once.
    pub async fn stop(self: &Arc<Self>) -> Result<(), Error> {
        self.all(|sessions, name| async move { sessions.stop_one(&name).await })
            .await
    }

    /// Ends a session and starts it again, as it was when the run began.
    async fn restart(&self, name: &str, fakes: bool) -> Result<(), Error> {
        self.stop_one(name).await?;
        self.start_one(name).await?;
        if fakes {
            self.fakes_one(name).await?;
        }
        Ok(())
    }

    fn e2e_dir(&self, session: &str) -> PathBuf {
        self.root.join(session).join("e2e")
    }
}

/// The `kill` of a test's process group, by its PID.
fn kill_group(pid: u32, signal: Signal) {
    if let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
        kill_process_group(pid, signal).unwrap_or_default();
    }
}

/// How a test process ended.
#[derive(Debug)]
struct Ended {
    ok: bool,
    timed_out: bool,
    cancelled: bool,
    output: String,
}

/// Runs the pool's tests in the sessions.
#[derive(Debug)]
pub struct Runner {
    pub sessions: Arc<Sessions>,
    pub suites: Vec<Suite>,
    /// `(suite index, test name)` of each test
    pub tests: Vec<(usize, String)>,
    pub artefacts: PathBuf,
    pub timeout: Duration,
    /// Watch mode: tests run in the foreground on the caller's terminal, with no timeout.
    pub watch: bool,
    pub cancel: CancellationToken,
    /// Whether the fakes are running now: a restart brings the session back as it was.
    pub fakes: AtomicBool,
}

impl Runner {
    async fn spawn_test(&self, session: &str, suite: &Suite, name: &str) -> Ended {
        let failed = |output: String| Ended {
            ok: false,
            timed_out: false,
            cancelled: false,
            output,
        };
        let session = match self.sessions.session(session) {
            Ok(session) => session,
            Err(error) => return failed(format!("could not start the test: {error}")),
        };
        let exe = suite.exe.clone();
        let command = match blocking(move || session.command(exe)).await {
            Ok(Ok(command)) => command,
            Ok(Err(error)) => return failed(format!("could not start the test: {error}")),
            Err(error) => return failed(format!("could not start the test: {error}")),
        };
        let mut command = Command::from(command);
        command.env_remove("ATRIA_INPUT_METHOD");
        command
            .args(["--ignored", "--exact", name, "--test-threads=1"])
            .current_dir(&suite.dir)
            .env("CARGO_MANIFEST_DIR", &suite.dir)
            .kill_on_drop(true);
        if self.watch {
            // on the person's terminal and in its foreground group: a paused test reads Enter from
            // it, and Ctrl-C reaches the test and the runner alike
            command
                .args(["--nocapture"])
                .env("ATRIA_TEST_PAUSE", "1")
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit());
        } else {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0);
        }
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return failed(format!("could not start the test: {error}")),
        };
        let pid = child.id();
        let finished = child.wait_with_output();
        tokio::pin!(finished);
        let (mut timed_out, mut cancelled) = (false, false);
        let limit = async {
            if self.watch {
                std::future::pending::<()>().await;
            } else {
                tokio::time::sleep(self.timeout).await;
            }
        };
        let result = tokio::select! {
            result = &mut finished => Some(result),
            () = limit => { timed_out = true; None }
            () = self.cancel.cancelled() => { cancelled = true; None }
        };
        let result = if let Some(result) = result {
            result
        } else {
            if let Some(pid) = pid {
                self.kill(pid, Signal::TERM);
            }
            if let Ok(result) = tokio::time::timeout(Duration::from_secs(5), &mut finished).await {
                result
            } else {
                if let Some(pid) = pid {
                    self.kill(pid, Signal::KILL);
                }
                finished.await
            }
        };
        match result {
            Ok(output) => Ended {
                ok: output.status.success() && !timed_out && !cancelled,
                timed_out,
                cancelled,
                output: format!(
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ),
            },
            Err(error) => Ended {
                ok: false,
                timed_out,
                cancelled,
                output: format!("waiting for the test: {error}"),
            },
        }
    }

    /// Signals a test: its process group, or in watch mode the process alone, since the group is
    /// the terminal's.
    fn kill(&self, pid: u32, signal: Signal) {
        if self.watch {
            if let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) {
                kill_process(pid, signal).unwrap_or_default();
            }
        } else {
            kill_group(pid, signal);
        }
    }

    /// Keeps a failed attempt's evidence under the artefacts and clears the session's `e2e` dirs.
    fn tidy(
        &self,
        session: &str,
        suite: &Suite,
        name: &str,
        attempt: usize,
        ended: Option<&Ended>,
    ) {
        let dir = self.sessions.e2e_dir(session);
        if let Some(ended) = ended {
            let target = evidence_dir(&self.artefacts, &suite.id, name, attempt);
            if fs::create_dir_all(&target).is_ok() {
                drop(fs::write(target.join("output.txt"), &ended.output));
                copy_dir(&dir, &target);
            }
        }
        drop(fs::remove_dir_all(&dir));
    }
}

/// Copies `from` into `to`, files and directories only; evidence is best effort.
fn copy_dir(from: &Path, to: &Path) {
    let Ok(entries) = fs::read_dir(from) else {
        return;
    };
    for entry in entries.flatten() {
        let target = to.join(entry.file_name());
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                if fs::create_dir_all(&target).is_ok() {
                    copy_dir(&entry.path(), &target);
                }
            }
            Ok(kind) if kind.is_file() => drop(fs::copy(entry.path(), target)),
            _ => {}
        }
    }
}

/// The line a failed test panicked with, for the report.
pub fn failure_note(output: &str) -> String {
    let mut lines = output.lines();
    while let Some(line) = lines.next() {
        // the place and the message: the thread is the test, which the line names already
        if let Some((_, at)) = line.split_once("panicked at ") {
            let next = lines.next().unwrap_or_default();
            return format!("{} {}", at.trim(), next.trim()).trim().to_owned();
        }
    }
    output
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// Cuts a note to a line the report can list.
fn shorten(note: &str) -> String {
    const LIMIT: usize = 200;
    if note.chars().count() <= LIMIT {
        return note.to_owned();
    }
    let mut cut: String = note.chars().take(LIMIT).collect();
    cut.push('…');
    cut
}

impl Exec for Runner {
    async fn run(&self, session: &str, job: &Job) -> Option<Attempt> {
        let (suite_index, name) = self.tests.get(job.test)?;
        let suite = self.suites.get(*suite_index)?;
        let started = Instant::now();
        let ended = self.spawn_test(session, suite, name).await;
        if ended.cancelled {
            self.tidy(session, suite, name, 0, None);
            return None;
        }
        let secs = started.elapsed().as_secs_f64();
        let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.tidy(session, suite, name, serial, (!ended.ok).then_some(&ended));
        if ended.timed_out {
            // what the killed test left running would trouble the next one
            let fakes = self.fakes.load(std::sync::atomic::Ordering::Relaxed);
            if let Err(error) = self.sessions.restart(session, fakes).await {
                crate::say(&format!("{error}"));
            }
        }
        let budget = !ended.ok && ended.output.contains(OVER_BUDGET);
        let note = (!ended.ok).then(|| {
            if ended.timed_out {
                format!("timed out after {} s", self.timeout.as_secs())
            } else {
                shorten(&failure_note(&ended.output))
            }
        });
        let attempt = Attempt {
            ok: ended.ok,
            budget,
            alone: job.alone,
            secs,
            session: session.to_owned(),
            evidence: (!ended.ok).then(|| {
                evidence_dir(&self.artefacts, &suite.id, name, serial)
                    .display()
                    .to_string()
            }),
            note,
        };
        let verdict = if ended.ok {
            "ok   "
        } else if budget {
            "BUDGET"
        } else {
            "FAIL "
        };
        crate::say(&format!(
            "{verdict} {}::{name} {secs:.1} s [{session}]{}{}",
            suite.id,
            if job.alone { " alone" } else { "" },
            if ended.ok {
                String::new()
            } else {
                format!(": {}", attempt.note.as_deref().unwrap_or_default())
            }
        ));
        Some(attempt)
    }
}

static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_note_is_cut_on_a_character() {
        let long = "ä".repeat(300);
        assert_eq!(shorten(&long).chars().count(), 201);
        assert_eq!(shorten("short"), "short");
    }

    #[test]
    fn a_session_is_a_directory_of_the_root_named_for_the_run() {
        let sessions = Sessions {
            root: PathBuf::from("/run/h"),
            prefix: "e2e1".into(),
            names: names("e2e1", 2),
            hyprland: true,
            bin: Some(PathBuf::from("/t/debug")),
            fakes_bin: Some(PathBuf::from("/t/debug/headless-fakes")),
            interrupt: Arc::default(),
        };
        let session = sessions.session("e2e1-1").expect("session");
        assert_eq!(session.dir(), Path::new("/run/h/e2e1-1"));
        assert!(sessions.session("e2e1/../x").is_err());
    }

    #[test]
    fn names_carry_the_prefix_and_an_index() {
        assert_eq!(names("e2e42", 2), ["e2e42-0", "e2e42-1"]);
    }

    #[test]
    fn only_a_directory_of_this_run_is_ours() {
        let root = tempfile::tempdir().expect("tempdir");
        let root = root.path();
        for name in [
            "e2e42-0", "e2e42-1", "e2e421-0", "e2e4", "default", "e2e42-", "e2e42",
        ] {
            fs::create_dir(root.join(name)).expect("mkdir");
        }
        assert!(is_ours(root, &root.join("e2e42-0"), "e2e42"));
        assert!(is_ours(root, &root.join("e2e42-1"), "e2e42"));
        // another run whose prefix starts with ours, other sessions, a bare prefix
        assert!(!is_ours(root, &root.join("e2e421-0"), "e2e42"));
        assert!(!is_ours(root, &root.join("e2e4"), "e2e42"));
        assert!(!is_ours(root, &root.join("default"), "e2e42"));
        assert!(!is_ours(root, &root.join("e2e42-"), "e2e42"));
        assert!(!is_ours(root, &root.join("e2e42"), "e2e42"));
        // an empty prefix names everything: never
        assert!(!is_ours(root, &root.join("e2e42-0"), ""));
    }

    #[test]
    fn a_path_outside_the_root_or_below_it_is_not_ours() {
        let root = tempfile::tempdir().expect("tempdir");
        let other = tempfile::tempdir().expect("tempdir");
        let root = root.path();
        fs::create_dir(other.path().join("e2e42-0")).expect("mkdir");
        fs::create_dir_all(root.join("e2e42-0/e2e42-1")).expect("mkdir");
        assert!(!is_ours(root, &other.path().join("e2e42-0"), "e2e42"));
        assert!(!is_ours(root, &root.join("e2e42-0/e2e42-1"), "e2e42"));
        assert!(!is_ours(root, &root.join("e2e42-0/../e2e42-0/x"), "e2e42"));
    }

    #[test]
    fn a_link_with_our_name_is_left_alone() {
        let root = tempfile::tempdir().expect("tempdir");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        fs::write(elsewhere.path().join("keep"), "x").expect("write");
        std::os::unix::fs::symlink(elsewhere.path(), root.path().join("e2e42-0")).expect("link");
        assert!(!is_ours(root.path(), &root.path().join("e2e42-0"), "e2e42"));
        assert_eq!(remove_dirs(root.path(), "e2e42"), Vec::<PathBuf>::new());
        assert!(elsewhere.path().join("keep").exists());
    }

    #[test]
    fn removing_takes_our_directories_and_nothing_else() {
        let root = tempfile::tempdir().expect("tempdir");
        for name in ["e2e42-0", "e2e42-1", "e2e421-0", "default"] {
            fs::create_dir_all(root.path().join(name).join("e2e")).expect("mkdir");
        }
        let mut removed = remove_dirs(root.path(), "e2e42");
        removed.sort();
        assert_eq!(
            removed,
            [root.path().join("e2e42-0"), root.path().join("e2e42-1")]
        );
        assert!(root.path().join("e2e421-0").exists());
        assert!(root.path().join("default").exists());
    }

    #[test]
    fn the_note_of_a_failure_is_its_panic() {
        let output = "running 1 test\ntest x ... FAILED\n\nfailures:\n\n---- x stdout ----\n\nthread 'x' panicked at tests/e2e.rs:12:5:\nthe text was wrong\nnote: run with RUST_BACKTRACE\n";
        assert_eq!(
            failure_note(output),
            "tests/e2e.rs:12:5: the text was wrong"
        );
        assert_eq!(failure_note("could not start\n"), "could not start");
    }
}
