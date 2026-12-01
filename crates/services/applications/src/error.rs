use atria_core::{FileWatchError, Recover, Recovery};

/// A boxed tokio error, which keeps tokio's types out of the public interface.
type Source = Box<dyn std::error::Error + Send + Sync>;

/// Why the applications service's run ends; the service retries both.
///
/// A desktop entry that can't be read, a missing directory and an unreadable count file aren't
/// errors: they are logged and left out.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A job on tokio's blocking pool didn't finish: it panicked, or the runtime is shutting
    /// down.
    #[error("a job on the blocking pool didn't finish")]
    Blocking(#[source] Source),
    /// Watching the directories failed: inotify can't be set up, a limit is reached, or reading
    /// its events failed.
    #[error("watching the applications' directories")]
    Watch(#[source] FileWatchError),
}

impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Blocking(_) => Recovery::Retry,
            Self::Watch(source) => source.recovery(),
        }
    }
}
