use std::io;

use atria_core::{ProcessError, Recover, Recovery, UnavailableReason};

/// Errors of atria-calculator.
///
/// A helper that crashes or takes too long isn't an error: its expression is answered and the
/// helper starts again.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The helper can't be started. A program that isn't there or isn't executable makes the
    /// service unavailable; any other failure is retried.
    #[error("starting the calculator's helper")]
    Start(#[source] ProcessError),
}

impl Recover for Error {
    /// A helper that isn't there or isn't executable stays so; a system out of processes or
    /// memory may recover.
    fn recovery(&self) -> Recovery {
        match self {
            Self::Start(ProcessError::Start { source, .. })
                if matches!(
                    source.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                Recovery::Unavailable
            }
            Self::Start(_) => Recovery::Retry,
        }
    }

    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        Some(UnavailableReason::NotRunning)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(kind: io::ErrorKind) -> Error {
        Error::Start(ProcessError::Start {
            command: "atria".into(),
            source: io::Error::from(kind),
        })
    }

    #[test]
    fn a_helper_that_is_not_there_stays_so_and_one_the_system_refused_is_retried() {
        for kind in [io::ErrorKind::NotFound, io::ErrorKind::PermissionDenied] {
            assert_eq!(start(kind).recovery(), Recovery::Unavailable, "{kind}");
        }
        assert_eq!(
            start(io::ErrorKind::OutOfMemory).recovery(),
            Recovery::Retry
        );
        assert_eq!(
            start(io::ErrorKind::NotFound).unavailable_reason(),
            Some(UnavailableReason::NotRunning)
        );
    }
}
