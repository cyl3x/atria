use std::{io, path::PathBuf};

use atria_core::{Recover, Recovery, UnavailableReason};

/// Errors of atria-pinentry. [`NoRuntimeDir`](Error::NoRuntimeDir) makes the service unavailable
/// (not configured); the others are retried.
///
/// A request the user cancels, or one nobody shows, isn't one: gpg-agent is told it was cancelled.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// There is no runtime directory to listen in: the shell wasn't started in a session.
    #[error("no socket for pinentry requests: there's no runtime directory")]
    NoRuntimeDir,
    /// The socket the pinentry program connects to couldn't be made.
    #[error("listening on {path}")]
    Bind {
        /// The socket's path.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// The socket couldn't be reached by the pinentry program.
    #[error("connecting to the shell on {path}")]
    Connect {
        /// The socket's path.
        path: PathBuf,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// Reading from or writing to the shell, or to gpg-agent, failed.
    #[error("talking to {peer}")]
    Io {
        /// Who was spoken to: `the shell` or `gpg-agent`.
        peer: &'static str,
        /// What failed.
        #[source]
        source: io::Error,
    },
    /// The shell sent a line that isn't part of the protocol.
    #[error("the shell's answer isn't understood")]
    Protocol(#[source] serde_json::Error),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::NoRuntimeDir => Recovery::Unavailable,
            _ => Recovery::Retry,
        }
    }

    fn unavailable_reason(&self) -> Option<UnavailableReason> {
        matches!(self, Self::NoRuntimeDir).then_some(UnavailableReason::NotConfigured)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_runtime_directory_is_unavailable_and_not_configured() {
        assert_eq!(Error::NoRuntimeDir.recovery(), Recovery::Unavailable);
        assert_eq!(
            Error::NoRuntimeDir.unavailable_reason(),
            Some(UnavailableReason::NotConfigured)
        );
        let io = Error::Io {
            peer: "the shell",
            source: io::Error::other("gone"),
        };
        assert_eq!(io.recovery(), Recovery::Retry);
        assert_eq!(io.unavailable_reason(), None);
    }
}
