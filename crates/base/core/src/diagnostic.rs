//! What `atria check` and the running shell report about a config.

use std::path::PathBuf;

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The config can't be used as written.
    Error,
    /// The config works, with a pitfall.
    Warning,
}

/// A file, and a place in it when the finding has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// The file, absolute as the compiler or the caller named it.
    pub path: PathBuf,
    /// Where in the file; `None` for a finding about the whole file.
    pub place: Option<Place>,
}

/// Bytes `start..end` of a file; `line` and `column` from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// The first byte.
    pub start: usize,
    /// One past the last byte.
    pub end: usize,
    /// The line of `start`.
    pub line: usize,
    // TODO(check C4): columns in characters for every source
    /// The column of `start`: bytes for Slint and the lints, characters for `settings.toml`.
    pub column: usize,
}

/// One finding about a config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Only an error fails a check.
    pub severity: Severity,
    /// A lint's rule, as `// atria: allow(<rule>)` takes it; `None` for anything else.
    pub code: Option<&'static str>,
    /// What is wrong.
    pub message: String,
    /// `None` for a finding about the whole config.
    pub primary: Option<Span>,
    /// The fix, when it is a line.
    pub help: Option<String>,
}
