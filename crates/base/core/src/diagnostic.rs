//! What `atria check` and the running shell report about a config.

use std::path::{Path, PathBuf};

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// The config can't be used as written.
    Error,
    /// The config works, with a pitfall.
    Warning,
}

impl Severity {
    /// `error` or `warning`, as every renderer names it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// A file, and a place in it when the finding has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// The file, absolute as the compiler or the caller named it.
    pub path: PathBuf,
    /// Where in the file; `None` for a finding about the whole file.
    pub place: Option<Place>,
}

/// Bytes `start..end` of a file; lines and columns from 1, columns in characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    /// The first byte.
    pub start: usize,
    /// One past the last byte.
    pub end: usize,
    /// The line of `start`.
    pub line: usize,
    /// The column of `start`.
    pub column: usize,
    /// The line of `end`.
    pub end_line: usize,
    /// The column of `end`, which is exclusive.
    pub end_column: usize,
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
    /// Other places. The one whose span equals `primary` labels the primary place itself.
    pub labels: Vec<Label>,
    /// Why it matters.
    pub notes: Vec<String>,
    /// The fix, when it is a line.
    pub help: Option<String>,
}

/// A place a finding points at, and what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    /// Where.
    pub span: Span,
    /// What the place is.
    pub text: String,
}

impl Diagnostic {
    /// An error about the whole config.
    #[must_use]
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Error,
            code: None,
            message: message.into(),
            primary: None,
            labels: Vec::new(),
            notes: Vec::new(),
            help: None,
        }
    }

    /// A warning about the whole config.
    #[must_use]
    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warning,
            ..Self::error(message)
        }
    }

    /// Points the finding at `span`.
    #[must_use]
    pub fn at(mut self, span: Span) -> Self {
        self.primary = Some(span);
        self
    }

    /// Adds a place with its text.
    #[must_use]
    pub fn label(mut self, span: Span, text: impl Into<String>) -> Self {
        self.labels.push(Label {
            span,
            text: text.into(),
        });
        self
    }

    /// Adds why it matters.
    #[must_use]
    pub fn note(mut self, text: impl Into<String>) -> Self {
        self.notes.push(text.into());
        self
    }

    /// Sets the fix.
    #[must_use]
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.help = Some(text.into());
        self
    }

    /// One line: `path:line:column: severity[code]: message`. The path is relative to `base`
    /// when it lies under it; `path: severity: message` without a place and
    /// `severity: message` without a file. Labels, notes and help are left out.
    #[must_use]
    pub fn short(&self, base: &Path) -> String {
        let severity = self.severity.as_str();
        let kind = match self.code {
            Some(code) => format!("{severity}[{code}]"),
            None => severity.to_owned(),
        };
        match &self.primary {
            None => format!("{kind}: {}", self.message),
            Some(Span { path, place: None }) => {
                format!(
                    "{}: {kind}: {}",
                    relative(path, base).display(),
                    self.message
                )
            }
            Some(Span {
                path,
                place: Some(place),
            }) => format!(
                "{}:{}:{}: {kind}: {}",
                relative(path, base).display(),
                place.line,
                place.column,
                self.message
            ),
        }
    }
}

/// `path` relative to `base`, or as given.
fn relative<'a>(path: &'a Path, base: &Path) -> &'a Path {
    path.strip_prefix(base).unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(place: Option<Place>) -> Span {
        Span {
            path: "/c/shell.slint".into(),
            place,
        }
    }

    const PLACE: Place = Place {
        start: 4,
        end: 9,
        line: 2,
        column: 5,
        end_line: 2,
        end_column: 10,
    };

    #[test]
    fn short_has_three_shapes() {
        let base = Path::new("/c");
        let error = Diagnostic::error("msg");
        assert_eq!(error.short(base), "error: msg");
        assert_eq!(
            error.clone().at(span(None)).short(base),
            "shell.slint: error: msg"
        );
        assert_eq!(
            error.clone().at(span(Some(PLACE))).short(base),
            "shell.slint:2:5: error: msg"
        );
        assert_eq!(
            Diagnostic::warning("msg")
                .at(span(Some(PLACE)))
                .short(Path::new("/other")),
            "/c/shell.slint:2:5: warning: msg"
        );
    }

    #[test]
    fn short_names_a_lints_rule_and_leaves_the_rest_out() {
        let lint = Diagnostic {
            code: Some("size-animated"),
            ..Diagnostic::warning("msg")
                .at(span(Some(PLACE)))
                .label(span(Some(PLACE)), "label")
                .note("note")
                .help("help")
        };
        assert_eq!(
            lint.short(Path::new("/c")),
            "shell.slint:2:5: warning[size-animated]: msg"
        );
    }
}
