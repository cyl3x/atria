//! What can go wrong in a session, with the messages the command prints.

use std::io;
use std::path::PathBuf;

/// A session operation that failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The session has no compositor that answers.
    #[error("no session running, start one with: headless -n {name} start")]
    NotRunning { name: String },
    #[error("already running: {}", dir.display())]
    AlreadyRunning { dir: PathBuf },
    /// `start` finds processes that carry the session's marker.
    #[error("processes of an earlier session are left, run: headless -n {name} stop")]
    LeftOver { name: String },
    /// `stop` could not end every process that carries the marker.
    #[error("processes of the session are still running: {}", pids_text(pids))]
    NotStopped { pids: Vec<u32> },
    #[error(
        "start: only {free_mib} MiB free in {}, at least 64 MiB are needed; headless list shows what the sessions take",
        root.display()
    )]
    NoSpace { free_mib: u64, root: PathBuf },
    /// A program the session needs is not there; the text says what to do.
    #[error("{0}")]
    MissingTool(String),
    /// The sandbox of a Hyprland session refused: one of its checks failed.
    #[error("Hyprland's sandbox exited, see {}", log.display())]
    Sandbox { log: PathBuf, output: String },
    /// A process of the session ended before it was ready.
    #[error("{what} exited, see {}", log.display())]
    Exited {
        what: String,
        log: PathBuf,
        output: String,
    },
    /// The compositor, PipeWire or a tool was not up in time.
    #[error("{message}, see {}", log.display())]
    TimedOut { message: String, log: PathBuf },
    /// The command's system bus is not the session's.
    #[error("the session's system bus is not the one this command would use")]
    SystemBus,
    /// A signal or the caller's cancel flag ended a `start`.
    #[error("interrupted")]
    Interrupted,
    /// An argument or a precondition the caller broke.
    #[error("{0}")]
    Invalid(String),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: io::Error,
    },
}

fn pids_text(pids: &[u32]) -> String {
    pids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

impl Error {
    pub(crate) fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }
}
