//! What the `Sources` global shows, asks and answers.

use atria_core::definition::{Action, Project, Query, Shape, View};

use crate::source::Spec;
use crate::user_dirs::UserDirs;

/// Why a source has no value, for the log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SourceFailureReason {
    /// A read failed another way, or a followed command ended: it is tried again after a pause
    /// (500 ms, doubling up to 30 s).
    #[default]
    Failed,
    /// The command isn't there, or the file isn't: a command waits for a refresh, a file for its
    /// name to appear.
    NotFound,
    /// The file may not be read: it is tried again after a pause.
    NotAllowed,
    /// A command took longer than 30 seconds and was ended: it is tried again after a pause.
    TimedOut,
    /// The source has neither a command nor a file to read.
    NotConfigured,
    /// The file isn't a regular file (a pipe, a device, a directory): follow `cat` for a pipe.
    NotSupported,
}

impl SourceFailureReason {
    /// The reason in a line of English for a person: what the system said stays in the log, since
    /// a command's own words may quote what it was given.
    pub(crate) const fn line(self) -> &'static str {
        match self {
            Self::Failed => "reading it failed; it is tried again",
            Self::NotFound => "the command or the file isn't there",
            Self::NotAllowed => "the file may not be read",
            Self::TimedOut => "the command took too long",
            Self::NotConfigured => "the source has no command or file",
            Self::NotSupported => "the file isn't a regular file",
        }
    }
}

/// What a source printed: the answer to `Sources.output`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Shape)]
pub struct SourceOutput {
    /// The latest value, trimmed: empty before the first read, and while the source prints
    /// nothing. It stays after the source failed, and goes when no counting window asks about the
    /// source any more.
    pub text: String,
}

/// Values from commands and files, for what no service covers (a custom bar module). A source runs while a
/// counting window's binding calls `Sources.output` with it: the call is the request, so a hidden window reads nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(global = "Sources")]
pub struct SourcesView {
    /// The user's well-known folders, from `user-dirs.dirs` in `$XDG_CONFIG_HOME` (`~/.config`):
    /// the folder the user chose, else the English name under the home directory. Empty until a
    /// counting window reads it for the first time, and while `$HOME` isn't set. It follows the
    /// file while a counting window reads it.
    #[view(watched)]
    pub user_dirs: UserDirs,
}

/// What the service publishes: the user's folders; the other values are the answers to `output`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourcesState {
    /// As last read.
    pub user_dirs: UserDirs,
}

impl Project<SourcesState> for SourcesView {
    fn project(state: &SourcesState, (): &()) -> Self {
        Self {
            user_dirs: state.user_dirs.clone(),
        }
    }
}

/// Reads the source again now, as when what it shows may have changed. Does nothing for a
/// source that no counting window asks about.
#[derive(Debug, Action)]
#[action(command)]
pub struct Refresh {
    /// The source, as `output` was called with it.
    pub source: Spec,
}

/// What the source prints; its `text` is empty until the source has a value. A source that fails
/// keeps its last value, and the log says why. The call is the request: the source runs
/// while a counting window's binding depends on the call, the same source in several
/// windows runs once, and the binding runs again when the answer changes. Call it with the
/// same `source` each time: two equal ones are one source, and one that differs in any
/// field is another.
#[derive(Debug, Clone, PartialEq, Eq, Query)]
#[query(answer = SourceOutput)]
pub struct Output {
    /// What to read.
    pub source: Spec,
}
