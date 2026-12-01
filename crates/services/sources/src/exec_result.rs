//! What `Exec.run` starts and `Exec.result` answers.

use atria_core::definition::{Action, Query, Shape, failure_reason};

/// Why a command didn't run: what `Exec.run-attempt` says when it has failed. A command that ran
/// and exited with a code is not a failure: its attempt is `done` and `exit-code` says how it ended.
#[failure_reason(
    failed = "The shell couldn't be started for another reason, or its end couldn't be waited for.",
    not_found = "`sh` isn't there.",
    not_allowed = "`sh` may not be run.",
    invalid = "The command is empty."
)]
pub enum ExecFailureReason {}

/// How a command that `run` started ended and what it wrote. The values are those of the last
/// call: empty until it ends.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
pub struct ExecResult {
    /// The exit code; 0 when a signal ended it, and 127 when `sh` could not be started or waited
    /// for.
    pub exit_code: i32,
    /// The number of the signal that ended it; 0 when it exited.
    pub signal: i32,
    /// The last 16 KiB or less of what it wrote to stdout, from the start of a line unless that
    /// is one long line, without trailing whitespace.
    pub stdout: String,
    /// The last 16 KiB or less of what it wrote to stderr, from the start of a line unless that
    /// is one long line, without trailing whitespace; the OS error when `sh` could not be started
    /// or waited for.
    pub stderr: String,
}

/// Runs a shell command (`sh -c`) in the background and keeps what it did under `id`, for
/// `result`.
///
/// The command gets the shell's environment without the variables of the shell's own systemd
/// unit, and its stdin is closed. Text from outside (a window title, a notification) never goes
/// into the command line: pass it to `spawn`.
///
/// The attempt (`run-attempt`) of an id is `busy` while the command runs and `done` when it
/// ended, whatever its exit code; `failed` when the command is empty or couldn't start. The same
/// command called again while it runs joins that run. Another command replaces it: the earlier
/// one goes on and its output is dropped. The result is kept only while a window asks `result`
/// with the id, so ask before the command ends.
#[derive(Debug, Action)]
#[action(command, target = id, attempt)]
pub(crate) struct Run {
    /// The config's name for the call, such as `"run-dialog"`.
    pub(crate) id: String,
    /// The command line.
    pub(crate) command: String,
}

/// What the command started by the last `run` with this `id` did. The result is kept while a
/// counting window's binding calls `Exec.result` with the id, and goes when none does; a `run`
/// whose id nobody asks about still runs, and its result goes when it ends. It is published once,
/// when the command ends, not streamed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Query)]
#[query(answer = ExecResult)]
pub struct Result {
    /// The name `run` was called with.
    pub id: String,
}
