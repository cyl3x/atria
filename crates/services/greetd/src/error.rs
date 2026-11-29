use std::io;
use std::path::PathBuf;

use atria_core::{Recover, Recovery};

/// A boxed error from a library, which keeps its type out of the public interface.
type Source = Box<dyn std::error::Error + Send + Sync>;

/// Errors of atria-greetd.
///
/// A failed login isn't one: it's the state's [`Stage::Failed`](crate::Stage::Failed). Neither is
/// a file that can't be written: that is logged, and the service keeps running.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The shell wasn't started by greetd: no socket was given, as `$GREETD_SOCK` is unset.
    #[error("not started by greetd (GREETD_SOCK is unset)")]
    NotUnderGreetd,
    /// greetd's socket can't be connected to.
    #[error("connecting to greetd at {path}")]
    Connect {
        /// The socket the service was created with.
        path: PathBuf,
        /// Why connecting failed.
        #[source]
        source: io::Error,
    },
    /// Sending a request to greetd failed.
    #[error("sending a request to greetd")]
    Send(#[source] io::Error),
    /// Receiving greetd's answer failed.
    #[error("receiving greetd's answer")]
    Receive(#[source] io::Error),
    /// greetd closed the connection.
    #[error("greetd closed the connection")]
    Closed,
    /// greetd's answer isn't one its protocol has.
    #[error("greetd's answer doesn't read")]
    Malformed(#[source] Source),
    /// greetd's answer is longer than any it sends.
    #[error("greetd's answer is {length} bytes long, more than any it sends")]
    TooLong {
        /// The length the answer announced.
        length: u32,
    },
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::NotUnderGreetd => Recovery::Unavailable,
            Self::Connect { source, .. } if source.kind() == io::ErrorKind::NotFound => {
                Recovery::Unavailable
            }
            Self::Connect { .. }
            | Self::Send(_)
            | Self::Receive(_)
            | Self::Closed
            | Self::Malformed(_)
            | Self::TooLong { .. } => Recovery::Retry,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    fn connect(kind: io::ErrorKind) -> Error {
        Error::Connect {
            path: PathBuf::from("/run/greetd.sock"),
            source: io::Error::from(kind),
        }
    }

    #[test]
    fn a_missing_socket_is_unavailable_and_any_other_failure_is_retried() {
        assert_eq!(
            connect(io::ErrorKind::NotFound).recovery(),
            Recovery::Unavailable
        );
        assert_eq!(
            connect(io::ErrorKind::ConnectionRefused).recovery(),
            Recovery::Retry
        );
        assert_eq!(Error::Closed.recovery(), Recovery::Retry);
        assert_eq!(Error::NotUnderGreetd.recovery(), Recovery::Unavailable);
    }
}
