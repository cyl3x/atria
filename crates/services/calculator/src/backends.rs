use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

/// How long one evaluation may take before the helper is killed.
pub(crate) const TIME_LIMIT: Duration = Duration::from_millis(500);

/// What the service runs, and how long it waits for it. Explicit, so a test runs a helper of its
/// own with a short limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backends {
    /// The helper's program.
    pub program: PathBuf,
    /// The helper's arguments.
    pub arguments: Vec<OsString>,
    /// How long one evaluation may take, counted from when the helper is loaded and has the
    /// expression.
    pub time_limit: Duration,
}

impl Backends {
    /// The machine's own: the running binary as `calculate`, with a limit of half a second. A
    /// binary that can't tell its own path is a helper that isn't there: the service is
    /// unavailable.
    #[must_use]
    pub fn system() -> Self {
        Self {
            program: std::env::current_exe().unwrap_or_default(),
            arguments: vec!["calculate".into()],
            time_limit: TIME_LIMIT,
        }
    }
}
