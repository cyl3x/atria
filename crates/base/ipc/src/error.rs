use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// Errors of the client.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `XDG_RUNTIME_DIR` isn't set to an absolute path, so there's no place for the IPC socket.
    #[error("XDG_RUNTIME_DIR is not set to an absolute path")]
    NoRuntimeDir,
    /// No instance listens on the display: there's no socket, or one that a crashed instance
    /// left.
    #[error("no atria runs on {display}")]
    NotRunning {
        /// The display, as `WAYLAND_DISPLAY` names it.
        display: String,
        /// The socket nobody listens on.
        socket: PathBuf,
    },
    /// Connecting to the IPC socket failed for another reason than nobody listening.
    #[error("connecting to {}", .path.display())]
    Connect {
        /// The socket.
        path: PathBuf,
        /// What connecting reported.
        #[source]
        source: io::Error,
    },
    /// The response didn't come within `after`: the first answer's limit, or the wait for a
    /// deferred one.
    #[error("no answer within {} s", .after.as_secs_f64())]
    TimedOut {
        /// How long the client waited.
        after: Duration,
    },
    /// Sending a request or receiving its response failed.
    #[error("talking to the shell")]
    Exchange {
        /// What failed: an IO error, or the shell closing the connection.
        #[source]
        source: io::Error,
    },
    /// The shell's response isn't one of the protocol's.
    #[error("malformed response")]
    Malformed {
        /// What parsing it reported.
        #[source]
        source: serde_json::Error,
    },
}
