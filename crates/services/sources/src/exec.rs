//! The `Exec` global and its service: shell lines (`shell`) and programs (`spawn`) that outlive
//! the shell, and commands whose output a window reads (`run`, `result`).

use std::collections::HashMap;
use std::convert::Infallible;
use std::future::{Future, ready};
use std::os::unix::process::ExitStatusExt as _;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_core::actor::{Attempt, Ctx, Done, Failure, Needs, Service, Surface, Work};
use atria_core::definition::{Action, Project, View};
use atria_core::{Counted, HelperKind};
use atria_dbus::Launcher;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::exec_result::{ExecFailureReason, ExecResult, Result as ResultOf, Run};

/// How much of a command's stdout and of its stderr is kept: the tail.
const OUTPUT_KEPT: usize = 16 * 1024;

/// How long a command that has ended waits for its pipes to close: a child it left running holds
/// them open.
const PIPE_GRACE: Duration = Duration::from_millis(100);

/// Runs commands and programs in the background. Stopping the service leaves what `shell` and
/// `spawn` started running; under systemd it outlives the shell in its scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(global = "Exec")]
pub(crate) struct ExecView {}

/// What the service publishes: nothing, the results are the answers to `result`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecState;

impl Project<ExecState> for ExecView {
    fn project(_state: &ExecState, (): &()) -> Self {
        Self {}
    }
}

/// Runs a shell command (`sh -c`) in the background, as `spawn(["sh", "-c", command])` does.
///
/// An application started from a command string gets a scope of its own under systemd, so it
/// outlives a restart of the shell, and the xdg-activation token of the window that called, so it
/// gets focus. An empty `command` does nothing, and what it prints is dropped. Pass text from
/// outside (a window title, a notification) as an argument of `spawn`, never inside `command`: the
/// shell would run what it contains.
#[derive(Debug, Action)]
#[action(command, activates)]
pub(crate) struct Shell {
    /// The command line.
    pub(crate) command: String,
    /// The activation token the window got.
    #[action(token)]
    pub(crate) token: Option<String>,
}

/// Starts a program in the background, without a shell: `argv[0]` is the program, looked up in
/// the shell's `PATH`, and the rest its arguments, so nothing needs quoting.
///
/// An empty `argv` does nothing, and what the program prints is dropped. It keeps the shell's
/// environment except the variables of the shell's own systemd unit (`NOTIFY_SOCKET`,
/// `INVOCATION_ID` and the like). Under systemd it runs in a scope of its own
/// (`app-atria-<program>-<pid>.scope`) with everything it starts, which outlives a restart of
/// the shell's service; without a user manager it runs in the shell's service.
///
/// It gets an xdg-activation token for the window that called, in `XDG_ACTIVATION_TOKEN` and
/// `DESKTOP_STARTUP_ID` (not the shell's own), so the compositor opens its first window where the
/// user was and a running application can raise its window.
#[derive(Debug, Action)]
#[action(command, activates)]
pub(crate) struct Spawn {
    /// The program, then its arguments.
    pub(crate) argv: Vec<String>,
    /// The activation token the window got.
    #[action(token)]
    pub(crate) token: Option<String>,
}

/// How the service starts programs.
#[derive(Debug, Clone)]
pub struct ExecConfig {
    launcher: Launcher,
}

impl ExecConfig {
    /// Programs go into scopes of the user's systemd manager, when there is one.
    #[must_use]
    pub fn user() -> Self {
        Self {
            launcher: Launcher::user(),
        }
    }

    /// Programs run in the shell's own cgroup, whatever the session has: for the headless session
    /// and tests, which have no manager to move them.
    #[must_use]
    pub fn without_scopes() -> Self {
        Self {
            launcher: Launcher::without_scopes(),
        }
    }
}

/// A `run` whose result is kept.
#[derive(Debug)]
struct Row {
    /// Which `run` it is, so the end of a command that was replaced or dropped is told apart.
    run: u64,
    result: ExecResult,
}

/// The service that runs the commands `Exec.shell`, `Exec.run` and `Exec.spawn` are given, as long
/// as the shell runs. It has no state and no backend that can fail; the results of `run` are
/// answers, kept while a counting window asks for their id.
#[derive(Debug)]
pub struct Exec {
    launcher: Launcher,
    rows: HashMap<String, Row>,
    /// Numbers the runs.
    runs: u64,
    /// Lists the commands of `run` in `msg stats`, once one ran.
    helper: Option<Counted>,
}

impl Service for Exec {
    const NAME: &'static str = "exec";
    const QUEUE: usize = 32;
    type Config = ExecConfig;
    type State = ExecState;
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<ExecView>()
            .failure::<ExecFailureReason>()
            .action(Self::shell)
            .action(Self::run)
            .action(Self::spawn)
            .query::<ResultOf>();
    }

    fn start(
        config: &ExecConfig,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Infallible>> {
        ctx.publish(ExecState);
        ready(Ok(Self {
            launcher: config.launcher.clone(),
            rows: HashMap::new(),
            runs: 0,
            helper: None,
        }))
    }

    /// Each id asked about holds its result.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        for ask in needs.queries::<ResultOf>() {
            work.hold_for("result", ask.id.clone(), Self::asked, Self::dropped);
        }
        work
    }
}

impl Exec {
    fn shell(&mut self, Shell { command, token }: Shell, ctx: &mut Ctx<Self>) {
        if !command.is_empty() {
            let argv = vec!["sh".to_owned(), "-c".to_owned(), command];
            ctx.detach(spawn(argv, self.launcher.with_activation_token(token)));
        }
    }

    fn run(&mut self, Run { id, command }: Run, ctx: &mut Ctx<Self>) -> Done<ExecFailureReason> {
        if command.is_empty() {
            return Err(Failure::new(
                ExecFailureReason::Invalid,
                "the command is empty",
            ));
        }
        self.runs += 1;
        let run = self.runs;
        // the last run's output goes: what a window sees is empty until this one ends
        let result = ExecResult::default();
        self.rows.insert(
            id.clone(),
            Row {
                run,
                result: result.clone(),
            },
        );
        answer_to(ctx, &id, result);
        let pending = ctx.attempt();
        let helper = self
            .helper
            .get_or_insert_with(|| Counted::shared(HelperKind::Exec, &(), "Exec.run"))
            .clone();
        ctx.spawn(
            async move {
                let (result, failure) = run_command(command, helper).await;
                Ended {
                    id,
                    run,
                    result,
                    failure,
                    pending,
                }
            },
            Self::run_ended,
        );
        Ok(())
    }

    fn spawn(&mut self, Spawn { argv, token }: Spawn, ctx: &mut Ctx<Self>) {
        if argv.is_empty() {
            tracing::debug!("Exec.spawn with an empty argv does nothing");
            return;
        }
        ctx.detach(spawn(argv, self.launcher.with_activation_token(token)));
    }

    /// An id is asked about: its result, if a `run` made one before the ask.
    fn asked(&mut self, id: &String, ctx: &mut Ctx<Self>) {
        if let Some(row) = self.rows.get(id) {
            answer_to(ctx, id, row.result.clone());
        }
    }

    /// No counting window asks about the id any more: its result goes, and the command, if it
    /// still runs, goes on unheard.
    fn dropped(&mut self, id: &String, _ctx: &mut Ctx<Self>) {
        self.rows.remove(id);
    }

    fn run_ended(&mut self, ended: Ended, ctx: &mut Ctx<Self>) {
        let Ended {
            id,
            run,
            result,
            failure,
            pending,
        } = ended;
        // a call that was replaced meanwhile finds its attempt taken over, and changes nothing
        match failure {
            Some(failure) => pending.fail(failure),
            None => pending.done(),
        }
        // replaced or dropped meanwhile
        if self.rows.get(&id).map(|row| row.run) != Some(run) {
            return;
        }
        if ctx.needs().queries::<ResultOf>().any(|ask| ask.id == id) {
            answer_to(ctx, &id, result.clone());
            self.rows.insert(id, Row { run, result });
        } else {
            self.rows.remove(&id);
        }
    }
}

/// What a `run` leaves when its command ended, for the actor.
struct Ended {
    id: String,
    run: u64,
    result: ExecResult,
    /// Why the command didn't run; `None` when it ran, whatever its exit code.
    failure: Option<Failure<ExecFailureReason>>,
    pending: Attempt<ExecFailureReason>,
}

fn answer_to(ctx: &mut Ctx<Exec>, id: &str, result: ExecResult) {
    ctx.answer(&ResultOf { id: id.to_owned() }, result);
}

/// The tail of a stream: its last [`OUTPUT_KEPT`] bytes at most.
#[derive(Debug, Default)]
struct Tail {
    bytes: Vec<u8>,
    /// The last byte that was dropped from the front.
    dropped: Option<u8>,
}

impl Tail {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        let excess = self.bytes.len().saturating_sub(OUTPUT_KEPT);
        if excess > 0 {
            self.dropped = self.bytes.get(excess - 1).copied();
            self.bytes.drain(..excess);
        }
    }

    /// The text from the first line start that was kept whole, without trailing whitespace.
    fn text(&self) -> String {
        let mut bytes = self.bytes.as_slice();
        if self.dropped.is_some_and(|byte| byte != b'\n') {
            // the first line is cut; a tail of one long line stays as it is
            if let Some(newline) = bytes.iter().position(|byte| *byte == b'\n') {
                bytes = bytes.get(newline + 1..).unwrap_or_default();
            }
        }
        String::from_utf8_lossy(bytes).trim_end().to_owned()
    }
}

/// Reads `pipe` into `tail` until it closes.
async fn drain(mut pipe: impl AsyncRead + Unpin, tail: Arc<Mutex<Tail>>) {
    let mut chunk = [0_u8; 4096];
    while let Ok(read @ 1..) = pipe.read(&mut chunk).await {
        let Some(read) = chunk.get(..read) else {
            return;
        };
        tail.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(read);
    }
}

/// `sh -c command` in a process group of its own, with the environment of the shell without its
/// unit's variables; its output goes to pipes.
fn sh(command: &str) -> tokio::process::Command {
    let mut shell = tokio::process::Command::new("sh");
    shell
        .arg("-c")
        .arg(command)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    atria_dbus::clear_unit_environment(&mut shell);
    shell
}

/// Runs `command` until it ends and returns what it did. What a child it left running writes
/// later is dropped.
async fn run_command(
    command: String,
    helper: Counted,
) -> (ExecResult, Option<Failure<ExecFailureReason>>) {
    run_command_with(sh(&command), Some(&helper)).await
}

/// Runs `shell` (with piped output) until it ends.
async fn run_command_with(
    shell: tokio::process::Command,
    helper: Option<&Counted>,
) -> (ExecResult, Option<Failure<ExecFailureReason>>) {
    let command = format!("{:?}", shell.as_std());
    let mut child = match atria_core::spawn_child(shell).await {
        Ok(child) => child,
        Err(error) => {
            tracing::warn!(command, %error, "command didn't run");
            let reason = match error.kind() {
                std::io::ErrorKind::NotFound => ExecFailureReason::NotFound,
                std::io::ErrorKind::PermissionDenied => ExecFailureReason::NotAllowed,
                _ => ExecFailureReason::Failed,
            };
            return (
                ExecResult {
                    exit_code: 127,
                    stderr: error.to_string(),
                    ..ExecResult::default()
                },
                Some(Failure::new(reason, "the shell couldn't be started")),
            );
        }
    };
    let run = helper.map(|helper| helper.start(child.id()));
    let (stdout, stderr) = (Arc::default(), Arc::default());
    // aborted with this call, and when the grace ends
    let mut readers = JoinSet::new();
    if let Some(pipe) = child.stdout.take() {
        readers.spawn(drain(pipe, Arc::clone(&stdout)));
    }
    if let Some(pipe) = child.stderr.take() {
        readers.spawn(drain(pipe, Arc::clone(&stderr)));
    }
    // waited for, so it doesn't linger as a zombie
    let status = match &run {
        Some(run) => run.reap(&mut child).await,
        None => child.wait().await,
    };
    // a child the command left running holds the pipes open: take what came
    let _closed = timeout(PIPE_GRACE, async {
        while readers.join_next().await.is_some() {}
    })
    .await;
    readers.abort_all();
    let text = |tail: &Mutex<Tail>| tail.lock().unwrap_or_else(PoisonError::into_inner).text();
    let (stdout, stderr): (String, String) = (text(&stdout), text(&stderr));
    if let Some(run) = &run
        && !stdout.is_empty()
    {
        run.lines(1);
    }
    match status {
        Ok(status) => (
            ExecResult {
                exit_code: status.code().unwrap_or(0),
                signal: status.signal().unwrap_or(0),
                stdout,
                stderr,
            },
            None,
        ),
        Err(error) => {
            tracing::warn!(command, %error, "command wasn't waited for");
            (
                ExecResult {
                    exit_code: 127,
                    signal: 0,
                    stdout,
                    stderr: error.to_string(),
                },
                Some(Failure::new(
                    ExecFailureReason::Failed,
                    "the command's end couldn't be waited for",
                )),
            )
        }
    }
}

/// Starts `argv[0]` with the rest as arguments through the launcher and returns when it ends. A
/// launch never fails for want of a user manager; a program that isn't there is logged.
async fn spawn(argv: Vec<String>, launcher: Launcher) {
    let Some((program, rest)) = argv.split_first() else {
        return;
    };
    match launcher.launch(program, rest).await {
        // waited for, so it doesn't linger as a zombie
        Ok(started) => {
            let _status = started.wait().await;
        }
        Err(error) => tracing::warn!(program, %error, "program didn't run"),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use atria_core::actor::{Demand, DemandOf};
    use atria_core::definition::{
        AnyQuery, AttemptKey, AttemptValue, Service as _, Wants, check_generated,
    };
    use atria_test_support::{PATIENCE, Running, until};
    use tokio::task::LocalSet;
    use tokio::time::timeout;

    use super::*;

    /// Waits until `marker` holds `text`.
    async fn written(marker: &Path, text: &str) {
        timeout(PATIENCE, async {
            while std::fs::read_to_string(marker).unwrap_or_default() != text {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    fn spawn_of(argv: &[&str], token: Option<&str>) -> Spawn {
        Spawn {
            argv: argv.iter().map(|part| (*part).to_owned()).collect(),
            token: token.map(str::to_owned),
        }
    }

    #[test]
    fn the_generated_file_is_the_committed_one() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Exec::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn nothing_is_ever_worked_for() {
        let exec = Exec {
            launcher: Launcher::without_scopes(),
            rows: HashMap::new(),
            runs: 0,
            helper: None,
        };
        assert_eq!(
            exec.work(&Needs::default()).described(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_spawn_and_a_shell_line_ask_their_window_for_a_token() {
        let definition = Exec::definition();
        let global = &definition.globals[0];
        let activates = |name: &str| {
            global
                .actions
                .iter()
                .find(|action| action.name == name)
                .map(|action| action.activates)
        };
        assert_eq!(activates("shell"), Some(true));
        assert_eq!(activates("spawn"), Some(true));
    }

    #[tokio::test]
    async fn the_service_runs_a_command_it_is_sent() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Exec>::start(ExecConfig::without_scopes());
                // a command sent while the service starts is dropped
                running.until_available().await;
                let dir = tempfile::tempdir().unwrap();
                let marker = dir.path().join("ran");
                running.mailbox.act(Shell {
                    command: format!("echo hi > {}", marker.display()),
                    token: None,
                });
                // the shell writes the file before it ends, so wait for the whole line
                written(&marker, "hi\n").await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn a_spawn_hands_the_program_its_activation_token() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Exec>::start(ExecConfig::without_scopes());
                // a command sent while the service starts is dropped
                running.until_available().await;
                let dir = tempfile::tempdir().unwrap();
                let marker = dir.path().join("token");
                let line = format!("echo \"[$XDG_ACTIVATION_TOKEN]\" > {}", marker.display());
                running
                    .mailbox
                    .act(spawn_of(&["sh", "-c", &line], Some("token-1")));
                written(&marker, "[token-1]\n").await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn a_shell_line_hands_the_program_its_activation_token() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Exec>::start(ExecConfig::without_scopes());
                // a command sent while the service starts is dropped
                running.until_available().await;
                let dir = tempfile::tempdir().unwrap();
                let marker = dir.path().join("token");
                running.mailbox.act(Shell {
                    command: format!("echo \"[$XDG_ACTIVATION_TOKEN]\" > {}", marker.display()),
                    token: Some("token-1".to_owned()),
                });
                written(&marker, "[token-1]\n").await;
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn the_service_starts_argv_zero_with_the_rest_and_an_empty_argv_does_nothing() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Exec>::start(ExecConfig::without_scopes());
                // a command sent while the service starts is dropped
                running.until_available().await;
                let dir = tempfile::tempdir().unwrap();
                let marker = dir.path().join("argv");
                running.mailbox.act(spawn_of(&[], None));
                running.mailbox.act(Shell {
                    command: String::new(),
                    token: None,
                });
                let line = format!("printf '%s|%s' \"$1\" \"$2\" > {}", marker.display());
                running.mailbox.act(spawn_of(
                    &["sh", "-c", &line, "sh", "one", "two words"],
                    None,
                ));
                written(&marker, "one|two words").await;
                running.shutdown().await;
            })
            .await;
    }

    fn asking(ids: &[&str]) -> DemandOf<Exec> {
        Demand {
            wants: Wants::default(),
            queries: ids
                .iter()
                .map(|id| {
                    AnyQuery::new(ResultOf {
                        id: (*id).to_owned(),
                    })
                })
                .collect(),
        }
    }

    fn needs_asking(ids: &[&str]) -> Needs<Exec> {
        ids.iter()
            .fold(Needs::default(), |needs, id| needs.query(result_of(id)))
    }

    fn result_of(id: &str) -> ResultOf {
        ResultOf { id: id.to_owned() }
    }

    fn started() -> (Exec, Ctx<Exec>) {
        let exec = Exec {
            launcher: Launcher::without_scopes(),
            rows: HashMap::new(),
            runs: 0,
            helper: None,
        };
        (exec, Ctx::detached())
    }

    /// Runs `command` under `"x"`, asked about, to its end.
    async fn ran(command: &str) -> ExecResult {
        let (mut exec, mut ctx) = started();
        ctx.set_needs(&needs_asking(&["x"]));
        exec.run(
            Run {
                id: "x".to_owned(),
                command: command.to_owned(),
            },
            &mut ctx,
        )
        .unwrap();
        Ctx::settle(&mut exec, &mut ctx).await.unwrap();
        ctx.answer_of(&result_of("x")).cloned().unwrap()
    }

    #[tokio::test]
    async fn a_command_that_exits_zero_reports_its_stdout() {
        let result = ran("echo hi; echo noise >&2").await;
        assert_eq!(
            result,
            ExecResult {
                exit_code: 0,
                signal: 0,
                stdout: "hi".to_owned(),
                stderr: "noise".to_owned(),
            }
        );
    }

    #[tokio::test]
    async fn a_failed_command_reports_its_code_and_stderr() {
        let result = ran("echo not found >&2; exit 127").await;
        assert_eq!(
            (result.exit_code, result.signal, result.stderr.as_str()),
            (127, 0, "not found")
        );
    }

    #[tokio::test]
    async fn a_command_ended_by_a_signal_reports_it() {
        let result = ran("kill -KILL $$").await;
        assert_eq!((result.exit_code, result.signal), (0, 9));
    }

    #[tokio::test]
    async fn a_long_output_keeps_its_tail_from_a_line_start() {
        // 5000 lines of 11 bytes: far over the 16 KiB kept
        let lines = "i=0; while [ $i -lt 5000 ]; do printf 'line %05d\\n' $i";
        let result = ran(&format!(
            "{lines}; printf 'err %05d\\n' $i >&2; i=$((i+1)); done"
        ))
        .await;
        for (text, last) in [
            (&result.stdout, "line 04999"),
            (&result.stderr, "err 04999"),
        ] {
            let width = last.len();
            assert!(text.len() <= OUTPUT_KEPT);
            assert!(text.len() > OUTPUT_KEPT - width - 1);
            assert!(text.ends_with(last));
            assert!(text.lines().all(|line| line.len() == width));
        }
        assert!(result.stdout.starts_with("line "));
    }

    #[tokio::test]
    async fn a_child_holding_the_pipes_does_not_hold_the_result() {
        let started = std::time::Instant::now();
        let result = ran("echo lost >&2; sleep 5 >&2 & exit 3").await;
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!((result.exit_code, result.stderr.as_str()), (3, "lost"));
    }

    #[tokio::test]
    async fn a_missing_sh_is_exit_127_with_the_os_error() {
        let (result, failure) =
            run_command_with(tokio::process::Command::new("/nonexistent/sh"), None).await;
        assert_eq!(result.exit_code, 127);
        assert!(result.stderr.contains("No such file"));
        assert_eq!(
            failure.map(|failure| failure.reason),
            Some(ExecFailureReason::NotFound),
            "a command that couldn't start fails its attempt"
        );
    }

    #[tokio::test]
    async fn a_command_clears_the_last_result_while_it_runs() {
        let (mut exec, mut ctx) = started();
        ctx.set_needs(&needs_asking(&["x"]));
        assert!(ctx.answer_of(&result_of("x")).is_none());
        exec.run(
            Run {
                id: "x".to_owned(),
                command: "exit 1".to_owned(),
            },
            &mut ctx,
        )
        .unwrap();
        let running = ctx.answer_of(&result_of("x")).cloned().unwrap();
        assert_eq!(running, ExecResult::default());
        Ctx::settle(&mut exec, &mut ctx).await.unwrap();
        let ended = ctx.answer_of(&result_of("x")).cloned().unwrap();
        assert_eq!(ended.exit_code, 1);
    }

    #[tokio::test]
    async fn a_second_run_of_an_id_replaces_the_first() {
        let (mut exec, mut ctx) = started();
        ctx.set_needs(&needs_asking(&["x"]));
        for command in ["sleep 0.3; echo first", "echo second"] {
            exec.run(
                Run {
                    id: "x".to_owned(),
                    command: command.to_owned(),
                },
                &mut ctx,
            )
            .unwrap();
        }
        Ctx::settle(&mut exec, &mut ctx).await.unwrap();
        let result = ctx.answer_of(&result_of("x")).cloned().unwrap();
        assert_eq!(result.stdout, "second");
        // the first ends later and is dropped
        tokio::time::sleep(Duration::from_millis(500)).await;
        Ctx::settle(&mut exec, &mut ctx).await.unwrap();
        let result = ctx.answer_of(&result_of("x")).cloned().unwrap();
        assert_eq!(result.stdout, "second");
    }

    #[tokio::test]
    async fn an_ask_after_the_run_finds_its_result() {
        let (mut exec, mut ctx) = started();
        ctx.set_needs(&needs_asking(&["x"]));
        exec.run(
            Run {
                id: "y".to_owned(),
                command: "echo late".to_owned(),
            },
            &mut ctx,
        )
        .unwrap();
        ctx.set_needs(&needs_asking(&["x", "y"]));
        exec.asked(&"y".to_owned(), &mut ctx);
        assert_eq!(
            ctx.answer_of(&result_of("y")).cloned(),
            Some(ExecResult::default()),
            "the run is under way: the result is empty"
        );
    }

    #[tokio::test]
    async fn an_unasked_result_goes_when_its_command_ends_and_when_its_ask_goes() {
        let (mut exec, mut ctx) = started();
        exec.run(
            Run {
                id: "x".to_owned(),
                command: "echo hi".to_owned(),
            },
            &mut ctx,
        )
        .unwrap();
        assert_eq!(exec.rows.len(), 1);
        Ctx::settle(&mut exec, &mut ctx).await.unwrap();
        assert!(exec.rows.is_empty());

        ctx.set_needs(&needs_asking(&["x"]));
        exec.run(
            Run {
                id: "x".to_owned(),
                command: "echo hi".to_owned(),
            },
            &mut ctx,
        )
        .unwrap();
        Ctx::settle(&mut exec, &mut ctx).await.unwrap();
        assert_eq!(exec.rows.len(), 1);
        exec.dropped(&"x".to_owned(), &mut ctx);
        assert!(exec.rows.is_empty());
    }

    #[test]
    fn each_id_asked_about_is_held() {
        let (exec, _ctx) = started();
        assert_eq!(
            exec.work(&needs_asking(&["a", "b"])).described(),
            vec![
                "result[\"a\"](held, ())".to_owned(),
                "result[\"b\"](held, ())".to_owned()
            ]
        );
    }

    #[tokio::test]
    async fn the_service_answers_a_result_to_a_window_that_asks() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Exec>::start(ExecConfig::without_scopes());
                // a command sent while the service starts is dropped
                running.until_available().await;
                running.mailbox.demand(asking(&["x"]));
                running.mailbox.act(Run {
                    id: "x".to_owned(),
                    command: "echo hi; exit 4".to_owned(),
                });
                let state = until(&mut running.snapshot, |state| {
                    state
                        .answer_of(&result_of("x"))
                        .is_some_and(|result| result.exit_code != 0)
                })
                .await;
                let result = state.answer_of(&result_of("x")).unwrap();
                assert_eq!((result.exit_code, result.stdout.as_str()), (4, "hi"));
                running.shutdown().await;
            })
            .await;
    }

    /// Calls a `run` as a window does, and returns its attempt.
    fn tried(running: &Running<Exec>, id: &str, command: &str) -> AttemptKey {
        running.call(Run {
            id: id.to_owned(),
            command: command.to_owned(),
        })
    }

    #[tokio::test]
    async fn a_run_is_busy_while_its_command_runs_and_done_with_any_exit_code() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Exec>::start(ExecConfig::without_scopes());
                running.until_available().await;
                running.mailbox.demand(asking(&["x"]));
                let key = tried(&running, "x", "sleep 0.3; exit 3");
                assert_eq!(running.attempts.read(&key), AttemptValue::BUSY);
                assert_eq!(running.attempt_ended(&key).await, AttemptValue::DONE);
                let state = until(&mut running.snapshot, |state| {
                    state
                        .answer_of(&result_of("x"))
                        .is_some_and(|result| result.exit_code == 3)
                })
                .await;
                assert!(state.query_failures.is_empty(), "an exit code is data");
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn an_empty_command_fails_its_attempt_invalid() {
        LocalSet::new()
            .run_until(async {
                let mut running = Running::<Exec>::start(ExecConfig::without_scopes());
                running.until_available().await;
                let key = tried(&running, "x", "");
                let failed = running.attempt_ended(&key).await;
                assert_eq!(
                    failed
                        .failure::<ExecFailureReason>()
                        .map(|failure| failure.reason),
                    Some(ExecFailureReason::Invalid)
                );
                running.shutdown().await;
            })
            .await;
    }

    #[tokio::test]
    async fn spawn_passes_the_arguments_as_they_are_without_a_shell() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("argv");
        let tricky = "a b; $(touch pwned) \"'*".to_owned();
        spawn(
            vec![
                "sh".into(),
                "-c".into(),
                format!("printf '%s' \"$1\" > {}", marker.display()),
                "sh".into(),
                tricky.clone(),
            ],
            Launcher::without_scopes(),
        )
        .await;
        assert_eq!(std::fs::read_to_string(marker).unwrap(), tricky);
        assert!(!Path::new("pwned").exists());

        // a program that doesn't exist is logged, never a panic
        spawn(
            vec!["/nonexistent/program".into()],
            Launcher::without_scopes(),
        )
        .await;
    }

    #[tokio::test]
    async fn an_empty_argv_starts_nothing() {
        spawn(Vec::new(), Launcher::without_scopes()).await;
    }
}
