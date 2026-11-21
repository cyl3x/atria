//! Ending one of the user's processes through a pidfd, so the signal can't reach a later process
//! that got the same pid.
//!
//! # Notes
//!
//! - **Signals:** a process is named by pid and start time. [`end`] opens a pidfd first, then
//!   checks the start time in `/proc/<pid>/stat` (another one is a later process that reused the
//!   pid: `Ended`) and the real uid (another user's: `NotOwned`), then sends with
//!   `pidfd_send_signal`: once opened, the descriptor can't reach another process. The kernel's
//!   refusal carries its message.

use std::fs;
use std::path::Path;

use atria_core::definition::Shape;
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, pidfd_open, pidfd_send_signal};

use crate::processes::{parse_stat, real_uid};
use crate::state::{ProcessId, SignalError};

/// What a signal does to a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
#[shape(name = "SystemSignal")]
pub enum SignalKind {
    /// Asks it to end, which it may handle (saving its work) or ignore.
    Term,
    /// Ends it at once.
    Kill,
}

/// Sends `signal` to `process` if it's still the process the id names and the user `uid` owns it,
/// as `proc` (`/proc`) describes it.
///
/// The pidfd is opened first and the process checked after: from then on the descriptor names
/// that process, whatever happens to its pid. Blocks for a few small reads.
///
/// # Errors
///
/// [`SignalError::Ended`] when no such process runs, [`SignalError::NotOwned`] when another user
/// owns it, and [`SignalError::Refused`] with the kernel's message for anything else.
pub(crate) fn end(
    proc: &Path,
    process: ProcessId,
    signal: SignalKind,
    uid: u32,
) -> Result<(), SignalError> {
    let pid = i32::try_from(process.pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or(SignalError::Ended)?;
    let pidfd = pidfd_open(pid, PidfdFlags::empty()).map_err(refused)?;
    let dir = proc.join(process.pid.to_string());
    let started = fs::read_to_string(dir.join("stat"))
        .ok()
        .and_then(|stat| parse_stat(&stat))
        .map(|stat| stat.id.started);
    if started != Some(process.started) {
        return Err(SignalError::Ended);
    }
    let owner = fs::read_to_string(dir.join("status"))
        .ok()
        .and_then(|status| real_uid(&status));
    if owner != Some(uid) {
        return Err(SignalError::NotOwned);
    }
    let signal = match signal {
        SignalKind::Term => rustix::process::Signal::TERM,
        SignalKind::Kill => rustix::process::Signal::KILL,
    };
    pidfd_send_signal(&pidfd, signal).map_err(refused)
}

fn refused(errno: Errno) -> SignalError {
    if errno == Errno::SRCH {
        SignalError::Ended
    } else {
        SignalError::Refused(errno.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pid_no_process_can_have_is_ended() {
        let proc = Path::new("/nonexistent");
        let id = |pid| ProcessId { pid, started: 0 };
        assert_eq!(
            end(proc, id(0), SignalKind::Term, 1000),
            Err(SignalError::Ended)
        );
        assert_eq!(
            end(proc, id(u32::MAX), SignalKind::Kill, 1000),
            Err(SignalError::Ended)
        );
    }
}
