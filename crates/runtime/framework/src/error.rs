use std::io;
use std::path::PathBuf;

use atria_core::FileWatchError;
use tokio::task::JoinError;

/// Errors of atria-framework. Problems in `settings.toml` aren't errors: they're
/// [`Problem`](crate::Problem)s, and loading goes on.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A relative path to watch couldn't be made absolute: the working directory is gone.
    #[error("resolving {}", .path.display())]
    Resolve {
        /// The relative path.
        path: PathBuf,
        /// Why the working directory couldn't be read.
        #[source]
        source: io::Error,
    },
    /// inotify couldn't be set up, usually because the per-user limit of inotify instances is
    /// reached (`fs.inotify.max_user_instances`).
    #[error("setting up inotify")]
    Inotify {
        /// What inotify or the runtime's reactor reported.
        #[source]
        source: FileWatchError,
    },
    /// Reading inotify events failed.
    #[error("reading inotify events")]
    Read {
        /// What the read reported.
        #[source]
        source: FileWatchError,
    },
    /// The blocking task that places the watches didn't finish: it panicked, or the runtime is
    /// shutting down.
    #[error("placing inotify watches")]
    Watch {
        /// Why the task didn't finish.
        #[source]
        source: JoinError,
    },
    /// `XDG_RUNTIME_DIR` isn't set to an absolute path, so there's no place for the IPC socket.
    #[error("XDG_RUNTIME_DIR is not set to an absolute path")]
    NoRuntimeDir,
    /// The IPC socket's directory couldn't be created, or isn't the user's own: a symlink, or a
    /// directory of another user.
    #[error("creating {}", .path.display())]
    CreateDir {
        /// The directory.
        path: PathBuf,
        /// What creating or checking it reported.
        #[source]
        source: io::Error,
    },
    /// The display's lock file couldn't be opened (a symlink in its place is refused) or locked.
    #[error("locking {}", .path.display())]
    Lock {
        /// The lock file.
        path: PathBuf,
        /// What opening or locking it reported.
        #[source]
        source: io::Error,
    },
    /// Another instance runs on the same Wayland display: it holds the display's lock.
    #[error(
        "atria already runs on {display}{}",
        .pid.map(|pid| format!(" (pid {pid})")).unwrap_or_default()
    )]
    AlreadyRunning {
        /// The display, as `WAYLAND_DISPLAY` names it.
        display: String,
        /// The other instance's process id, unless it hasn't written it yet.
        pid: Option<u32>,
    },
    /// The IPC socket couldn't be bound, or a stale one couldn't be removed.
    #[error("listening on {}", .path.display())]
    Listen {
        /// The socket.
        path: PathBuf,
        /// What binding or removing it reported.
        #[source]
        source: io::Error,
    },
}
