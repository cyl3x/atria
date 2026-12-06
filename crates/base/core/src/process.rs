//! Child processes on the services runtime: the one driver for running a command and for
//! following its output.
//!
//! [`Process`] describes a program; [`run`](Process::run) runs it once with a time limit and
//! captures its output, [`follow`](Process::follow) keeps it running and yields its stdout line by
//! line. The spawn itself runs on the blocking pool ([`spawn_child`]); after it, the pipes are
//! polled by the runtime's IO driver and tokio reaps the child, so a silent followed process wakes
//! nobody. A run's one timer is its limit.
//!
//! - **Killing:** a process starts as the leader of a group of its own, and a [`Followed`] or a
//!   running [`run`](Process::run) that is dropped, or timed out, kills the whole group with
//!   `SIGKILL`, so the children of a shell command go with it, and tokio reaps the leader in the
//!   background. A grandchild that leaves the group (`setsid`) isn't reached by the kill;
//!   [`Followed::stop`] closes the pipes first, so a leader that cleans up after its children when
//!   its pipes close gets to.
//! - **Bounds:** everything a process prints is untrusted: a run's stdout is limited
//!   ([`MAX_OUTPUT`]), a followed line is cut at [`MAX_LINE`], and only the last [`MAX_STDERR`]
//!   bytes of stderr are kept.
//! - **Secrets:** the input for stdin is never shown by `Debug` and never part of an error. The
//!   command itself is: it is on the command line anyway.
//!
//! The module doesn't read files or watch for a program to appear, and it doesn't restart
//! anything: what a failure means is the service's, through [`Recover`].

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use rustix::process::{Pid, PidfdFlags, Signal, kill_process_group, pidfd_open};
use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, Interest};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;
use zeroize::Zeroizing;

use crate::{Recover, Recovery, spawn_blocking};

mod counted;

pub use counted::{Counted, HelperKind, HelperMetrics, Run, helper_metrics};

/// The most stdout a [`run`](Process::run) accepts before it kills the process.
pub const MAX_OUTPUT: usize = 1024 * 1024;

/// The longest line [`Followed::next_line`] returns; the rest of a longer line is dropped.
pub const MAX_LINE: usize = 64 * 1024;

/// How much of the end of stderr is kept.
pub const MAX_STDERR: usize = 4 * 1024;

/// What a shell says for a command it found but can't execute, and for one it didn't find.
const NOT_EXECUTABLE: i32 = 126;
const NOT_FOUND: i32 = 127;

/// How long a followed process that ended gets to flush its stderr.
const STDERR_GRACE: Duration = Duration::from_millis(100);

/// How long a followed process whose pipes were closed gets to exit before its group is killed:
/// long enough for a helper to end what it started outside its group.
pub const STOP_PATIENCE: Duration = Duration::from_millis(500);

/// The longest stderr text an error carries: a line for a bar, not a log.
const SHORT: usize = 200;

const CHUNK: usize = 8 * 1024;

/// Bytes for a process's stdin, kept out of `Debug` output and wiped when dropped.
#[derive(Clone, Default)]
struct Input(Zeroizing<Vec<u8>>);

impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Input(..)")
    }
}

/// A program to run, as a plain description: nothing starts until [`run`](Self::run) or
/// [`follow`](Self::follow).
#[derive(Debug, Clone)]
pub struct Process {
    program: OsString,
    arguments: Vec<OsString>,
    /// What errors call it.
    label: String,
    shell: bool,
    stdin: StdinChoice,
    counted: Option<Counted>,
}

/// What a process gets on stdin.
#[derive(Debug, Clone, Default)]
enum StdinChoice {
    #[default]
    Closed,
    Input(Input),
    Kept,
}

impl Process {
    /// A shell command, run as `sh -c command`. The shell's exit codes 126 and 127 (not
    /// executable, not found) are [`ProcessError::NotRunnable`].
    #[must_use]
    pub fn shell(command: &str) -> Self {
        Self {
            program: "sh".into(),
            arguments: vec!["-c".into(), command.into()],
            label: command.to_owned(),
            shell: true,
            stdin: StdinChoice::Closed,
            counted: None,
        }
    }

    /// A program with arguments, looked up in `PATH`, without a shell. Both take OS strings, so a
    /// path that isn't UTF-8 is representable; errors call the program by its lossy form.
    #[must_use]
    pub fn program<I, A>(program: impl AsRef<OsStr>, arguments: I) -> Self
    where
        I: IntoIterator<Item = A>,
        A: AsRef<OsStr>,
    {
        let program = program.as_ref();
        Self {
            program: program.to_owned(),
            arguments: arguments
                .into_iter()
                .map(|argument| argument.as_ref().to_owned())
                .collect(),
            label: program.to_string_lossy().into_owned(),
            shell: false,
            stdin: StdinChoice::Closed,
            counted: None,
        }
    }

    /// Text for the process's stdin, closed after it; without it stdin is `/dev/null`.
    ///
    /// It is the place for a secret: stdin can't be read through `/proc`, nothing here prints it,
    /// and the copy this description keeps is wiped when it is dropped (the caller's `input`
    /// stays the caller's to wipe). The later of `input` and [`keep_stdin`](Self::keep_stdin)
    /// wins.
    #[must_use]
    pub fn input(mut self, input: &str) -> Self {
        self.stdin = if input.is_empty() {
            StdinChoice::Closed
        } else {
            StdinChoice::Input(Input(Zeroizing::new(input.as_bytes().to_vec())))
        };
        self
    }

    /// Keeps stdin open for the caller, who takes it with [`Followed::take_stdin`].
    ///
    /// [`follow`](Self::follow) doesn't write or close it. [`run`](Self::run) ignores this, as a
    /// run waits for the process to end and needs its stdin closed.
    #[must_use]
    pub fn keep_stdin(mut self) -> Self {
        self.stdin = StdinChoice::Kept;
        self
    }

    /// Counts the runs, lines and CPU time of this process into `row`, which `msg stats` lists.
    #[must_use]
    pub fn counted(mut self, row: &Counted) -> Self {
        self.counted = Some(row.clone());
        self
    }

    async fn start(&mut self) -> Result<Started, ProcessError> {
        let mut command = Command::new(&self.program);
        command
            .args(&self.arguments)
            .stdin(match self.stdin {
                StdinChoice::Closed => Stdio::null(),
                StdinChoice::Input(_) | StdinChoice::Kept => Stdio::piped(),
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let child = spawn_child(command)
            .await
            .map_err(|source| ProcessError::Start {
                command: self.label.clone(),
                source,
            })?;
        let run = self.counted.as_ref().map(|row| row.start(child.id()));
        Ok(Started { child, run })
    }

    fn stopped(&self, status: ExitStatus, stderr: &[u8]) -> ProcessError {
        let stderr = short(stderr);
        let command = self.label.clone();
        match status.code() {
            Some(NOT_EXECUTABLE | NOT_FOUND) if self.shell => {
                ProcessError::NotRunnable { command, stderr }
            }
            _ => ProcessError::Exited {
                command,
                status,
                stderr,
            },
        }
    }

    /// Runs the process to its end and returns what it printed.
    ///
    /// The process is killed with its group when it takes longer than `limit`, prints more than
    /// [`MAX_OUTPUT`], or when the returned future is dropped.
    ///
    /// A process that exits with a failure code still returns its output; only a shell's 126 and
    /// 127 are errors.
    ///
    /// # Errors
    ///
    /// [`ProcessError::Start`] when it can't be started, [`ProcessError::NotRunnable`] for a shell
    /// command that isn't there, [`ProcessError::TimedOut`], [`ProcessError::TooMuchOutput`], and
    /// [`ProcessError::Read`] when a pipe fails.
    pub async fn run(mut self, limit: Duration) -> Result<Output, ProcessError> {
        let mut started = self.start().await?;
        let stdin = started.child.stdin.take();
        let (Some(stdout), Some(stderr)) =
            (started.child.stdout.take(), started.child.stderr.take())
        else {
            return Err(self.no_pipes());
        };
        let input = match std::mem::take(&mut self.stdin) {
            StdinChoice::Input(input) => input,
            StdinChoice::Closed | StdinChoice::Kept => Input::default(),
        };
        let read_error = |source| ProcessError::Read {
            command: self.label.clone(),
            source,
        };
        let work = async {
            let write = async {
                if let Some(mut stdin) = stdin {
                    // a broken pipe is a process that didn't want its input; its output says
                    // the rest
                    let _unwanted = stdin.write_all(&input.0).await;
                }
                Ok::<_, ProcessError>(())
            };
            let out = async {
                read_limited(stdout, MAX_OUTPUT)
                    .await
                    .map_err(|failure| match failure {
                        Overflow::Io(source) => read_error(source),
                        Overflow::Limit => ProcessError::TooMuchOutput {
                            command: self.label.clone(),
                            limit: MAX_OUTPUT,
                        },
                    })
            };
            let err = async { read_tail(stderr).await.map_err(read_error) };
            let ((), out, err) = tokio::try_join!(write, out, err)?;
            let status = started.reap().await.map_err(read_error)?;
            Ok::<_, ProcessError>(Output {
                stdout: String::from_utf8_lossy(&out).into_owned(),
                stderr: String::from_utf8_lossy(&err).into_owned(),
                status,
            })
        };
        let output = match timeout(limit, work).await {
            Ok(output) => output?,
            Err(_elapsed) => {
                return Err(ProcessError::TimedOut {
                    command: self.label,
                    limit,
                });
            }
        };
        if !output.stdout.is_empty() {
            started.count_lines(1);
        }
        match output.status.code() {
            Some(NOT_EXECUTABLE | NOT_FOUND) if self.shell => Err(ProcessError::NotRunnable {
                command: self.label,
                stderr: short(output.stderr.as_bytes()),
            }),
            _ => Ok(output),
        }
    }

    /// Starts the process and follows its stdout. Dropping the [`Followed`] kills it with its
    /// group.
    ///
    /// # Errors
    ///
    /// [`ProcessError::Start`] when it can't be started.
    pub async fn follow(mut self) -> Result<Followed, ProcessError> {
        let mut started = self.start().await?;
        let (Some(stdout), Some(stderr)) =
            (started.child.stdout.take(), started.child.stderr.take())
        else {
            return Err(self.no_pipes());
        };
        let mut kept = None;
        if let Some(mut stdin) = started.child.stdin.take() {
            match std::mem::take(&mut self.stdin) {
                StdinChoice::Input(input) => {
                    // a task of its own: the input may be larger than the pipe, and the process
                    // may not read it before it prints
                    tokio::spawn(async move {
                        // a process that doesn't want its input answers without it
                        let _unwanted = stdin.write_all(&input.0).await;
                    });
                }
                StdinChoice::Kept => kept = Some(stdin),
                StdinChoice::Closed => {}
            }
        }
        Ok(self.followed(started, stdout, stderr, kept))
    }

    fn followed(
        self,
        started: Started,
        stdout: ChildStdout,
        stderr: ChildStderr,
        stdin: Option<ChildStdin>,
    ) -> Followed {
        Followed {
            process: self,
            started,
            stdin,
            stdout,
            stderr: Some(stderr),
            pending: Vec::new(),
            skipping: false,
            stdout_open: true,
            stderr_tail: Vec::new(),
            stdout_chunk: vec![0; CHUNK],
            stderr_chunk: vec![0; CHUNK],
        }
    }

    fn no_pipes(&self) -> ProcessError {
        ProcessError::Start {
            command: self.label.clone(),
            source: io::Error::other("no pipes"),
        }
    }
}

/// Starts `command` on the blocking pool.
///
/// A spawn returns only once the child has called `exec` (the parent waits for it), and loading
/// the program can wait on a busy disk, so it never runs on the services runtime. A program that
/// is busy is tried again for half a second. A child whose future was dropped meanwhile is
/// killed.
///
/// # Errors
///
/// Whatever [`Command::spawn`] reports.
pub async fn spawn_child(mut command: Command) -> io::Result<Child> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    drop(spawn_blocking(move || {
        let spawned = spawn_unbusy(&mut command);
        if let Err(Ok(mut child)) = sender.send(spawned) {
            // the caller stopped waiting: nobody would reap or kill it
            let _killed = child.start_kill();
        }
    }));
    receiver
        .await
        .unwrap_or_else(|_closed| Err(io::Error::other("the spawning job was cancelled")))
}

/// How often and how long a spawn waits for a program that is busy: a fork elsewhere in the
/// process still holds the write end of a file just written, until its own exec.
const BUSY_TRIES: u32 = 50;
const BUSY_WAIT: Duration = Duration::from_millis(10);

/// [`Command::spawn`], again while the program is busy for a short while.
#[expect(
    clippy::disallowed_methods,
    reason = "nothing announces that another fork let go of the file; this runs on the blocking pool"
)]
fn spawn_unbusy(command: &mut Command) -> io::Result<Child> {
    let mut tries = 0;
    loop {
        match command.spawn() {
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy && tries < BUSY_TRIES =>
            {
                tries += 1;
                std::thread::sleep(BUSY_WAIT);
            }
            spawned => return spawned,
        }
    }
}

/// A started process that is killed with its group when dropped, unless it was waited for.
struct Started {
    child: Child,
    run: Option<Run>,
}

impl Started {
    /// The leader's pid; `None` once it was reaped, when its number may be someone else's.
    fn pid(&self) -> Option<Pid> {
        self.child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
    }

    fn kill_group(&self) {
        let Some(pid) = self.pid() else {
            return;
        };
        // ESRCH: the group is gone already, which is what this wants
        let _gone = kill_process_group(pid, Signal::KILL);
    }

    /// Resolves once the leader has exited, without reaping it: its pid stays its own, so a kill
    /// of its group afterwards can't reach a process that took the number. Pending when the
    /// kernel offers no pidfd; the caller bounds the wait.
    async fn exited(&self) {
        let Some(pid) = self.pid() else {
            return;
        };
        if !pid_exited(pid).await {
            std::future::pending::<()>().await;
        }
    }

    /// Waits for the leader and reaps it, counting its CPU time for a counted process.
    async fn reap(&mut self) -> io::Result<ExitStatus> {
        match &self.run {
            Some(run) => run.reap(&mut self.child).await,
            None => self.child.wait().await,
        }
    }

    fn count_lines(&self, count: u64) {
        if let Some(run) = &self.run {
            run.lines(count);
        }
    }
}

/// Resolves to `true` once the process `pid` has exited, without reaping it; `false` at once when
/// the kernel offers no pidfd.
async fn pid_exited(pid: Pid) -> bool {
    let Ok(pidfd) = pidfd_open(pid, PidfdFlags::empty()) else {
        return false;
    };
    #[expect(
        deprecated,
        reason = "its replacement is unsafe, which this crate denies; the condition it states \
                  holds: the OwnedFd stays open and the same until the AsyncFd drops it"
    )]
    let Ok(pidfd) = AsyncFd::with_interest(pidfd, Interest::READABLE) else {
        return false;
    };
    // readable once the process exits; an error says nothing more about it
    let _exited = pidfd.readable().await;
    true
}

impl Drop for Started {
    fn drop(&mut self) {
        self.kill_group();
    }
}

/// What a finished [`Process::run`] printed.
#[derive(Debug, Clone)]
pub struct Output {
    /// Its stdout, with invalid UTF-8 replaced.
    pub stdout: String,
    /// The end of its stderr, at most [`MAX_STDERR`] bytes.
    pub stderr: String,
    /// How it ended.
    pub status: ExitStatus,
}

/// A running process whose stdout is read line by line. Dropping it kills the process group.
/// Services runtime only.
#[derive(Debug)]
pub struct Followed {
    process: Process,
    started: Started,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
    stderr: Option<ChildStderr>,
    pending: Vec<u8>,
    /// The rest of a line longer than [`MAX_LINE`] is being dropped.
    skipping: bool,
    stdout_open: bool,
    stderr_tail: Vec<u8>,
    stdout_chunk: Vec<u8>,
    stderr_chunk: Vec<u8>,
}

impl fmt::Debug for Started {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Started")
            .field("pid", &self.child.id())
            .field("run", &self.run)
            .finish()
    }
}

impl Followed {
    /// The process's stdin, once, when the process was built with
    /// [`keep_stdin`](Process::keep_stdin); `None` otherwise and after the first call.
    ///
    /// Dropping it closes the process's stdin. It is tokio's [`ChildStdin`]: writing to it from a
    /// task of its own keeps a slow reader from blocking [`next_line`](Self::next_line).
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }

    /// The next line of stdout without its line break, cut at [`MAX_LINE`] bytes, invalid UTF-8
    /// replaced.
    ///
    /// Cancel-safe: a dropped future loses nothing. Stderr is read meanwhile, so the process never
    /// blocks on a full pipe.
    ///
    /// # Errors
    ///
    /// When the process has ended and its last line was returned: [`ProcessError::Exited`], or
    /// [`ProcessError::NotRunnable`] for a shell command that isn't there; the process is reaped.
    /// [`ProcessError::Read`] when the pipe fails.
    pub async fn next_line(&mut self) -> Result<String, ProcessError> {
        loop {
            if let Some(line) = self.take_line() {
                return Ok(line);
            }
            if !self.stdout_open {
                return Err(self.ended().await);
            }
            tokio::select! {
                read = self.stdout.read(&mut self.stdout_chunk) => {
                    let read = read.map_err(|source| self.read_error(source))?;
                    if read == 0 {
                        self.stdout_open = false;
                    } else {
                        let chunk = self.stdout_chunk.get(..read).unwrap_or_default();
                        take_chunk(&mut self.pending, &mut self.skipping, chunk);
                    }
                }
                read = read_some(&mut self.stderr, &mut self.stderr_chunk) => {
                    match read {
                        Ok(0) | Err(_) => self.stderr = None,
                        Ok(read) => {
                            let chunk = self.stderr_chunk.get(..read).unwrap_or_default();
                            keep_tail(&mut self.stderr_tail, chunk);
                        }
                    }
                }
            }
        }
    }

    /// Stops the process and waits until it is reaped, so it is gone when this returns: closes
    /// its pipes, gives it [`STOP_PATIENCE`] to exit, then kills its group with `SIGKILL`.
    ///
    /// Closing first lets a leader end what it started outside its group (a program `pam_exec`
    /// runs in a session of its own), which a kill of the group never reaches. A stdin handed out
    /// by [`take_stdin`](Self::take_stdin) is the caller's to close. Dropping a [`Followed`]
    /// kills the group at once, without waiting.
    pub async fn stop(self) {
        let Self {
            mut started,
            stdin,
            stdout,
            stderr,
            ..
        } = self;
        drop((stdin, stdout, stderr));
        // a leader that didn't exit in time is killed below with the rest
        let _in_time = timeout(STOP_PATIENCE, started.exited()).await;
        started.kill_group();
        // the exit status of a process stopped for this is of no interest
        let _stopped = started.reap().await;
    }

    fn read_error(&self, source: io::Error) -> ProcessError {
        ProcessError::Read {
            command: self.process.label.clone(),
            source,
        }
    }

    /// The next complete line in `pending`, or the unfinished last one once stdout is closed.
    fn take_line(&mut self) -> Option<String> {
        if let Some(end) = self.pending.iter().position(|byte| *byte == b'\n') {
            let mut line: Vec<u8> = self.pending.drain(..=end).collect();
            line.pop();
            self.started.count_lines(1);
            return Some(String::from_utf8_lossy(&line).into_owned());
        }
        if !self.stdout_open && !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.started.count_lines(1);
            return Some(String::from_utf8_lossy(&line).into_owned());
        }
        None
    }

    /// Reaps the process once stdout is closed and says how it ended.
    async fn ended(&mut self) -> ProcessError {
        let status = self.started.reap().await;
        if let Some(stderr) = &mut self.stderr {
            // a grandchild may hold stderr open: wait for what is already written, not for it
            let rest = timeout(STDERR_GRACE, async {
                while let Ok(read) = stderr.read(&mut self.stderr_chunk).await {
                    if read == 0 {
                        break;
                    }
                    keep_tail(
                        &mut self.stderr_tail,
                        self.stderr_chunk.get(..read).unwrap_or_default(),
                    );
                }
            })
            .await;
            drop(rest);
            self.stderr = None;
        }
        match status {
            Ok(status) => self.process.stopped(status, &self.stderr_tail),
            Err(source) => self.read_error(source),
        }
    }
}

/// Appends what stdout gave to `pending`: complete lines stay, a line that grows beyond
/// [`MAX_LINE`] is cut there and its rest dropped up to the next line break.
fn take_chunk(pending: &mut Vec<u8>, skipping: &mut bool, mut chunk: &[u8]) {
    while !chunk.is_empty() {
        if *skipping {
            let Some(end) = chunk.iter().position(|byte| *byte == b'\n') else {
                return;
            };
            *skipping = false;
            chunk = chunk.get(end + 1..).unwrap_or_default();
            continue;
        }
        let (take, found) = match chunk.iter().position(|byte| *byte == b'\n') {
            Some(end) => (end + 1, true),
            None => (chunk.len(), false),
        };
        // the lines of this chunk that came before are complete: only the one growing counts
        let line_start = pending
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |end| end + 1);
        let room = MAX_LINE.saturating_sub(pending.len() - line_start);
        let (head, rest) = chunk.split_at(take);
        let (kept, _) = head.split_at(head.len().min(room));
        pending.extend_from_slice(kept);
        if head.len() > room && !found {
            // too long: what is kept ends the line, as if a break followed
            pending.push(b'\n');
            *skipping = true;
        } else if head.len() > room {
            // the break itself didn't fit: end the line there
            pending.push(b'\n');
        }
        chunk = rest;
    }
}

/// Keeps the last [`MAX_STDERR`] bytes of everything given.
fn keep_tail(tail: &mut Vec<u8>, chunk: &[u8]) {
    tail.extend_from_slice(chunk);
    let excess = tail.len().saturating_sub(MAX_STDERR);
    tail.drain(..excess);
}

async fn read_some(stderr: &mut Option<ChildStderr>, chunk: &mut [u8]) -> io::Result<usize> {
    match stderr {
        Some(stderr) => stderr.read(chunk).await,
        None => std::future::pending().await,
    }
}

enum Overflow {
    Io(io::Error),
    Limit,
}

/// Everything `reader` gives, unless it is more than `limit` bytes.
async fn read_limited(
    mut reader: impl AsyncRead + Unpin,
    limit: usize,
) -> Result<Vec<u8>, Overflow> {
    let mut all = Vec::new();
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = reader.read(&mut chunk).await.map_err(Overflow::Io)?;
        if read == 0 {
            return Ok(all);
        }
        all.extend_from_slice(chunk.get(..read).unwrap_or_default());
        if all.len() > limit {
            return Err(Overflow::Limit);
        }
    }
}

/// The last [`MAX_STDERR`] bytes `reader` gives, reading to its end.
async fn read_tail(mut reader: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut tail = Vec::new();
    let mut chunk = vec![0; CHUNK];
    loop {
        let read = reader.read(&mut chunk).await?;
        if read == 0 {
            return Ok(tail);
        }
        keep_tail(&mut tail, chunk.get(..read).unwrap_or_default());
    }
}

/// The last line of `stderr` that says anything, cut to [`SHORT`] characters.
fn short(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    line.chars().take(SHORT).collect()
}

/// Why a process couldn't be run or followed.
#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    /// The program couldn't be started: it isn't there, isn't executable, or the system is out of
    /// processes or descriptors.
    #[error("starting {command}")]
    Start {
        /// The command or program.
        command: String,
        /// What the system said.
        #[source]
        source: io::Error,
    },
    /// A shell couldn't find or execute the command (exit code 127 or 126); `stderr` is its last
    /// line.
    #[error("{command} can't run: {stderr}")]
    NotRunnable {
        /// The command.
        command: String,
        /// The shell's complaint, short.
        stderr: String,
    },
    /// A followed process ended, which a follower doesn't expect.
    #[error("{command} ended with {status}{}", detail(stderr))]
    Exited {
        /// The command or program.
        command: String,
        /// How it ended.
        status: ExitStatus,
        /// The last line of its stderr, short; empty when it said nothing.
        stderr: String,
    },
    /// A run took longer than its limit and was killed.
    #[error("{command} took longer than {limit:?} and was killed")]
    TimedOut {
        /// The command or program.
        command: String,
        /// The limit.
        limit: Duration,
    },
    /// A run printed more than [`MAX_OUTPUT`] bytes and was killed.
    #[error("{command} printed more than {limit} bytes and was killed")]
    TooMuchOutput {
        /// The command or program.
        command: String,
        /// The limit.
        limit: usize,
    },
    /// Reading from or waiting for the process failed.
    #[error("reading from {command}")]
    Read {
        /// The command or program.
        command: String,
        /// What the system said.
        #[source]
        source: io::Error,
    },
}

fn detail(stderr: &str) -> String {
    if stderr.is_empty() {
        String::new()
    } else {
        format!(": {stderr}")
    }
}

impl Recover for ProcessError {
    /// [`Recovery::Unavailable`] for a program that isn't there or can't be run by this user
    /// ([`Start`](Self::Start) with `NotFound` or `PermissionDenied`, and
    /// [`NotRunnable`](Self::NotRunnable)); [`Recovery::Retry`] for the rest.
    fn recovery(&self) -> Recovery {
        match self {
            Self::NotRunnable { .. } => Recovery::Unavailable,
            Self::Start { source, .. }
                if matches!(
                    source.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                Recovery::Unavailable
            }
            Self::Start { .. }
            | Self::Exited { .. }
            | Self::TimedOut { .. }
            | Self::TooMuchOutput { .. }
            | Self::Read { .. } => Recovery::Retry,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::time::Instant;

    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn a_line_within_the_limit_is_whole_after_lines_of_the_same_chunk() {
        let long = vec![b'a'; MAX_LINE - 5];
        let mut chunk = b"first
"
        .to_vec();
        chunk.extend_from_slice(&long);
        chunk.push(b'\n');
        let (mut pending, mut skipping) = (Vec::new(), false);
        take_chunk(&mut pending, &mut skipping, &chunk);
        assert_eq!(pending, chunk);
    }

    /// Whether the process `pid` is gone, or only a zombie that its parent hasn't reaped.
    fn gone(pid: &str) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => stat
                .rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z')),
            Err(_) => true,
        }
    }

    async fn gone_soon(pid: &str) -> bool {
        for _ in 0..100 {
            if gone(pid) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    }

    #[tokio::test]
    async fn a_program_another_thread_still_writes_starts_once_it_is_closed() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("helper");
        let mut file = std::fs::File::create(&path).unwrap();
        file.write_all(b"#!/bin/sh\necho ok\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        // a fork elsewhere in the process holds the write end open until its exec: exec says busy
        let closing = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(file);
        });
        let output = Process::program(&path, std::iter::empty::<&str>())
            .run(SECOND * 10)
            .await
            .unwrap();
        closing.await.unwrap();
        assert_eq!(output.stdout, "ok\n");
    }

    fn counted_row(name: &str) -> (Counted, impl Fn() -> HelperMetrics + use<>) {
        let row = Counted::shared(HelperKind::Script, &name.to_owned(), name);
        let name = name.to_owned();
        let read = move || {
            helper_metrics()
                .into_iter()
                .find(|row| row.name == name)
                .unwrap()
        };
        (row, read)
    }

    #[tokio::test]
    async fn a_counted_run_counts_its_run_its_output_and_its_cpu_time() {
        let (row, read) = counted_row("count-run");
        let output = Process::shell("i=0; while [ $i -lt 40000 ]; do i=$((i+1)); done; echo done")
            .counted(&row)
            .run(SECOND * 30)
            .await
            .unwrap();
        assert_eq!(output.stdout, "done\n");
        let counted = read();
        assert_eq!((counted.runs, counted.running, counted.lines), (1, 0, 1));
        assert!(
            counted.cpu_us >= 30_000,
            "a busy loop is CPU time: {counted:?}"
        );
    }

    #[tokio::test]
    async fn a_counted_run_counts_what_its_shell_waited_for() {
        let (row, read) = counted_row("count-pipeline");
        let busy = "i=0; while [ $i -lt 40000 ]; do i=$((i+1)); done";
        Process::shell(&format!("({busy}) | ({busy}) | cat"))
            .counted(&row)
            .run(SECOND * 30)
            .await
            .unwrap();
        assert!(read().cpu_us >= 60_000, "both stages count: {:?}", read());
    }

    #[tokio::test]
    async fn a_counted_follow_counts_lines_and_the_cpu_of_what_runs() {
        let (row, read) = counted_row("count-follow");
        let mut followed =
            Process::shell("for i in 1 2 3 4 5; do echo $i; done; (while :; do :; done); true")
                .counted(&row)
                .follow()
                .await
                .unwrap();
        for _ in 0..5 {
            line(&mut followed).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let counted = read();
        assert_eq!((counted.runs, counted.running, counted.lines), (1, 1, 5));
        assert!(
            counted.cpu_us > 0,
            "a busy child is read while it runs: {counted:?}"
        );
        followed.stop().await;
        let counted = read();
        assert_eq!(counted.running, 0, "{counted:?}");
    }

    #[tokio::test]
    async fn an_uncounted_process_counts_nothing() {
        let (_row, read) = counted_row("count-none");
        Process::shell("echo a; echo b")
            .run(SECOND * 10)
            .await
            .unwrap();
        let mut followed = Process::shell("echo a").follow().await.unwrap();
        line(&mut followed).await.unwrap();
        let counted = read();
        assert_eq!(
            (counted.runs, counted.running, counted.lines, counted.cpu_us),
            (0, 0, 0, 0)
        );
    }

    #[tokio::test]
    async fn a_run_captures_both_outputs_and_the_status() {
        let output = Process::shell("printf ' 42 \\n'; echo oops >&2; exit 3")
            .run(SECOND * 10)
            .await
            .unwrap();
        assert_eq!(output.stdout, " 42 \n");
        assert_eq!(output.stderr, "oops\n");
        assert_eq!(output.status.code(), Some(3));
    }

    #[tokio::test]
    async fn input_goes_to_stdin_and_never_to_the_command_line_or_debug() {
        let secret = "482915\n";
        let process = Process::shell("cat; echo \"$0 $*\"").input(secret);
        assert!(!format!("{process:?}").contains("482915"));
        let output = process.run(SECOND * 10).await.unwrap();
        assert_eq!(output.stdout, "482915\nsh \n");
        // a command that doesn't read its input still answers
        let output = Process::shell("echo no")
            .input(secret)
            .run(SECOND * 10)
            .await;
        assert_eq!(output.unwrap().stdout, "no\n");
    }

    async fn line(followed: &mut Followed) -> Result<String, ProcessError> {
        timeout(SECOND * 10, followed.next_line()).await.unwrap()
    }

    #[tokio::test]
    async fn a_followed_process_keeps_its_stdin_until_it_is_dropped() {
        use tokio::io::AsyncWriteExt as _;

        let mut followed = Process::program("cat", [] as [&str; 0])
            .keep_stdin()
            .follow()
            .await
            .unwrap();
        let mut stdin = followed.take_stdin().unwrap();
        assert!(followed.take_stdin().is_none(), "only once");
        stdin.write_all(b"one\ntwo\n").await.unwrap();
        assert_eq!(line(&mut followed).await.unwrap(), "one");
        assert_eq!(line(&mut followed).await.unwrap(), "two");

        drop(stdin);
        let ended = line(&mut followed).await.unwrap_err();
        assert_matches!(ended, ProcessError::Exited { .. });
    }

    /// A command whose spawn takes `delay`: the child sleeps between `fork` and `exec`, which the
    /// parent waits for, as it waits for a program that loads slowly.
    #[expect(
        unsafe_code,
        reason = "test: only a pre_exec hook can slow a spawn down"
    )]
    #[expect(
        clippy::disallowed_methods,
        reason = "test: the hook sleeps in the child"
    )]
    fn slow_to_start(delay: Duration) -> Command {
        let mut command = Command::new("true");
        // SAFETY: the hook runs in the forked child and only sleeps, which allocates nothing
        // and takes no lock.
        unsafe {
            command.pre_exec(move || {
                std::thread::sleep(delay);
                Ok(())
            });
        }
        command
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_slow_spawn_leaves_the_runtime_running() {
        let ticks = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = std::sync::Arc::clone(&ticks);
        let ticker = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let mut child = spawn_child(slow_to_start(Duration::from_millis(300)))
            .await
            .unwrap();
        let seen = ticks.load(std::sync::atomic::Ordering::Relaxed);
        ticker.abort();
        assert!(child.wait().await.unwrap().success());
        assert!(seen >= 10, "the runtime ticked {seen} times in 300 ms");
    }

    #[tokio::test]
    async fn stdin_is_not_kept_without_asking_and_the_later_call_wins() {
        let mut plain = Process::shell("echo x").follow().await.unwrap();
        assert!(plain.take_stdin().is_none());
        let mut input = Process::shell("echo x")
            .keep_stdin()
            .input("a")
            .follow()
            .await
            .unwrap();
        assert!(input.take_stdin().is_none());
        let mut kept = Process::shell("echo x")
            .input("a")
            .keep_stdin()
            .follow()
            .await
            .unwrap();
        assert!(kept.take_stdin().is_some());
        let output = Process::shell("echo x")
            .keep_stdin()
            .run(SECOND * 10)
            .await
            .unwrap();
        assert_eq!(output.stdout, "x\n");
    }

    #[tokio::test]
    async fn a_missing_command_is_unavailable_with_the_shells_words() {
        let error = Process::shell("atria-no-such-command")
            .run(SECOND * 10)
            .await
            .unwrap_err();
        assert_matches!(error, ProcessError::NotRunnable { .. });
        assert_eq!(error.recovery(), Recovery::Unavailable);
        assert!(error.to_string().contains("atria-no-such-command"));

        let error = Process::program("/nonexistent/program", ["x"])
            .run(SECOND)
            .await
            .unwrap_err();
        assert_matches!(error, ProcessError::Start { .. });
        assert_eq!(error.recovery(), Recovery::Unavailable);
        assert!(
            Process::program("/nonexistent/program", ["x"])
                .follow()
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_run_over_its_limit_is_killed_with_its_children() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let script = format!("sleep 60 & echo $! > {}; wait", pidfile.display());
        let started = Instant::now();
        let error = Process::shell(&script)
            .run(Duration::from_millis(300))
            .await
            .unwrap_err();
        assert_matches!(error, ProcessError::TimedOut { .. });
        assert_eq!(error.recovery(), Recovery::Retry);
        assert!(started.elapsed() < SECOND * 5);
        let pid = std::fs::read_to_string(pidfile).unwrap();
        assert!(gone_soon(pid.trim()).await, "the child outlived its shell");
    }

    #[tokio::test]
    async fn a_run_that_prints_too_much_is_killed() {
        let started = Instant::now();
        let error = Process::shell("yes").run(SECOND * 30).await.unwrap_err();
        assert_matches!(error, ProcessError::TooMuchOutput { .. });
        assert!(started.elapsed() < SECOND * 10);
    }

    #[tokio::test]
    async fn a_follow_gives_lines_cut_to_the_limit_and_ends_as_an_error() {
        let mut followed = Process::shell(
            "printf 'a\\nb \\npartial'; head -c 200000 /dev/zero | tr '\\0' x; echo; echo after; echo bad >&2; exit 3",
        )
        .follow().await
        .unwrap();
        assert_eq!(followed.next_line().await.unwrap(), "a");
        assert_eq!(followed.next_line().await.unwrap(), "b ");
        let long = followed.next_line().await.unwrap();
        assert_eq!(long.len(), MAX_LINE, "the line is cut, not read whole");
        assert!(long.starts_with("partialxxx"));
        assert_eq!(followed.next_line().await.unwrap(), "after");
        let ended = followed.next_line().await.unwrap_err();
        assert_matches!(&ended, ProcessError::Exited { status, stderr, .. }
                if status.code() == Some(3) && stderr == "bad");
        assert_eq!(ended.recovery(), Recovery::Retry);
    }

    #[tokio::test]
    async fn the_last_line_without_a_break_counts() {
        let mut followed = Process::shell("printf 'x\\ny'").follow().await.unwrap();
        assert_eq!(followed.next_line().await.unwrap(), "x");
        assert_eq!(followed.next_line().await.unwrap(), "y");
        assert!(followed.next_line().await.is_err());
    }

    #[tokio::test]
    async fn a_silent_follow_waits_and_dropping_it_kills_the_group() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let script = format!("sleep 60 & echo $! > {}; echo up; wait", pidfile.display());
        let mut followed = Process::shell(&script).follow().await.unwrap();
        assert_eq!(followed.next_line().await.unwrap(), "up");
        let quiet = timeout(Duration::from_millis(300), followed.next_line()).await;
        assert!(quiet.is_err(), "a silent process gave a line");
        let pid = std::fs::read_to_string(pidfile).unwrap();
        assert!(!gone(pid.trim()));
        drop(followed);
        assert!(gone_soon(pid.trim()).await, "the child outlived the drop");
    }

    #[tokio::test]
    async fn stopping_a_follow_that_ignores_its_pipes_kills_it_after_the_patience() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let script = format!("echo $$ > {}; echo up; exec sleep 60", pidfile.display());
        let mut followed = Process::shell(&script).follow().await.unwrap();
        assert_eq!(followed.next_line().await.unwrap(), "up");
        let stopping = Instant::now();
        followed.stop().await;
        let took = stopping.elapsed();
        assert!(
            took >= STOP_PATIENCE,
            "killed before its patience: {took:?}"
        );
        assert!(took < SECOND * 3, "{took:?}");
        let pid = std::fs::read_to_string(pidfile).unwrap();
        assert!(
            !std::path::Path::new(&format!("/proc/{}", pid.trim())).exists(),
            "reaped, not a zombie"
        );
    }

    #[tokio::test]
    async fn stopping_a_follow_closes_its_pipes_first_so_the_leader_ends_what_left_its_group() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        // `set -m` puts the background job in a group of its own, which a group kill misses
        let script = format!(
            "set -m; sleep 60 & child=$!; echo $child > {}; echo up; read line; kill $child; exit 0",
            pidfile.display()
        );
        let mut followed = Process::shell(&script).keep_stdin().follow().await.unwrap();
        assert_eq!(line(&mut followed).await.unwrap(), "up");
        let pid = std::fs::read_to_string(pidfile).unwrap();
        assert!(!gone(pid.trim()));
        let stopping = Instant::now();
        followed.stop().await;
        assert!(
            stopping.elapsed() < STOP_PATIENCE,
            "the leader exited on its own"
        );
        assert!(gone_soon(pid.trim()).await, "the child outlived its leader");
    }

    #[tokio::test]
    async fn a_followed_process_gets_its_input_on_stdin_and_then_its_end() {
        let mut followed = Process::program("cat", [] as [&str; 0])
            .input("one\ntwo\n")
            .follow()
            .await
            .unwrap();
        assert_eq!(line(&mut followed).await.unwrap(), "one");
        assert_eq!(line(&mut followed).await.unwrap(), "two");
        let ended = line(&mut followed).await.unwrap_err();
        assert_matches!(ended, ProcessError::Exited { .. });
    }

    #[test]
    fn long_and_odd_stderr_is_shortened_to_its_last_line() {
        assert_eq!(short(b"first\n\nsecond  \n\n"), "second");
        assert_eq!(short(&[b'a'; 1000]).len(), SHORT);
        assert_eq!(short(b""), "");
        let mut tail = Vec::new();
        keep_tail(&mut tail, &vec![b'x'; MAX_STDERR]);
        keep_tail(&mut tail, b"yz");
        assert_eq!(tail.len(), MAX_STDERR);
        assert!(tail.ends_with(b"xyz"));
    }
}

#[cfg(test)]
mod properties {
    use proptest::collection::vec;
    use proptest::prelude::*;

    use super::*;

    /// The lines `Followed::next_line` returns for `stream` read in pieces of the given sizes, and
    /// the most stdout it holds back at once.
    fn lines_of(stream: &[u8], cuts: &[usize]) -> (Vec<Vec<u8>>, usize) {
        let mut pending = Vec::new();
        let mut skipping = false;
        let mut lines = Vec::new();
        let mut most = 0;
        let mut rest = stream;
        for cut in cuts.iter().copied().chain(std::iter::once(usize::MAX)) {
            let (piece, after) = rest.split_at(cut.min(rest.len()));
            rest = after;
            take_chunk(&mut pending, &mut skipping, piece);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let mut line: Vec<u8> = pending.drain(..=end).collect();
                line.pop();
                lines.push(line);
            }
            most = most.max(pending.len());
        }
        if !pending.is_empty() {
            lines.push(pending);
        }
        (lines, most)
    }

    fn streams() -> impl Strategy<Value = Vec<u8>> {
        let long = MAX_LINE + 3;
        prop_oneof![
            vec(prop_oneof![Just(b'\n'), Just(b'a'), any::<u8>()], 0..300),
            vec(prop_oneof![0_usize..50, long - 6..long + 1], 1..4).prop_map(|sizes| {
                sizes
                    .into_iter()
                    .flat_map(|size| std::iter::repeat_n(b'a', size).chain(*b"\n"))
                    .collect()
            }),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn lines_are_the_same_whatever_the_reads(
            stream in streams(),
            cuts in vec(prop_oneof![0_usize..10, MAX_LINE - 2..MAX_LINE + 3], 0..12),
        ) {
            prop_assert_eq!(lines_of(&stream, &cuts).0, lines_of(&stream, &[]).0);
        }

        #[test]
        fn no_line_is_longer_than_the_limit_and_none_is_held_longer(
            stream in streams(),
            cuts in vec(0_usize..5000, 0..12),
        ) {
            let (lines, most) = lines_of(&stream, &cuts);
            prop_assert!(lines.iter().all(|line| line.len() <= MAX_LINE));
            prop_assert!(most <= MAX_LINE);
        }

        #[test]
        fn what_follows_a_cut_line_is_not_a_line_of_its_own(
            size in MAX_LINE + 1..MAX_LINE + 8,
            cut in MAX_LINE - 1..MAX_LINE + 9,
        ) {
            let mut stream = vec![b'a'; size];
            stream.extend_from_slice(b"\nnext\n");
            let (lines, _) = lines_of(&stream, &[cut]);
            prop_assert_eq!(lines, vec![vec![b'a'; MAX_LINE], b"next".to_vec()]);
        }

        #[test]
        fn a_line_within_the_limit_is_returned_whole(
            sent in vec(vec(1_u8..=255, 0..40), 0..6),
            cuts in vec(0_usize..30, 0..10),
        ) {
            let sent: Vec<Vec<u8>> = sent
                .into_iter()
                .map(|line| line.into_iter().filter(|byte| *byte != b'\n').collect())
                .collect();
            let stream: Vec<u8> = sent.iter().flat_map(|line| line.iter().copied().chain(*b"\n")).collect();
            prop_assert_eq!(lines_of(&stream, &cuts).0, sent);
        }
    }
}
