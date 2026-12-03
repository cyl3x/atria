//! [`Problem`]: something wrong in the settings file, with where it is. Problems never stop
//! loading; what to do with them (log, show) is the caller's.

use std::fmt;
use std::ops::Range;
use std::path::PathBuf;

use atria_core::{Diagnostic, Place, Span};

/// Something wrong in a file the shell reads, such as a syntax error or a value of the wrong type.
///
/// Displays as `path:line:column: message`, or `path: message` without a position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The file, as the caller named it.
    pub path: PathBuf,
    /// Where in the file; `None` when the problem concerns the whole file, such as one that can't
    /// be read.
    pub position: Option<Place>,
    /// What's wrong, lowercase, without a trailing period.
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.position {
            Some(Place { line, column, .. }) => write!(
                f,
                "{}:{line}:{column}: {}",
                self.path.display(),
                self.message
            ),
            None => write!(f, "{}: {}", self.path.display(), self.message),
        }
    }
}

impl From<&Problem> for Diagnostic {
    /// The problem as an error at its place.
    fn from(problem: &Problem) -> Self {
        Diagnostic::error(problem.message.clone()).at(Span {
            path: problem.path.clone(),
            place: problem.position,
        })
    }
}

/// The place of the bytes `span` in `text`; a start past the end or inside a character counts as
/// the end of the text.
pub(crate) fn place_at(text: &str, span: Range<usize>) -> Place {
    let (start, line, column) = position(text, span.start);
    let (end, end_line, end_column) = position(text, span.end.max(start));
    Place {
        start,
        end,
        line,
        column,
        end_line,
        end_column,
    }
}

/// The offset, line and column of the byte `offset`; one past the end or inside a character
/// counts as the end of the text.
fn position(text: &str, offset: usize) -> (usize, usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
    (
        before.len(),
        before.matches('\n').count() + 1,
        before.get(line_start..).unwrap_or_default().chars().count() + 1,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_path_line_column_and_message() {
        let problem = Problem {
            path: PathBuf::from("/home/user/.config/atria/settings.toml"),
            position: Some(Place {
                line: 3,
                column: 14,
                start: 20,
                end: 27,
                end_line: 3,
                end_column: 21,
            }),
            message: "`accent` expects a colour".to_owned(),
        };
        assert_eq!(
            problem.to_string(),
            "/home/user/.config/atria/settings.toml:3:14: `accent` expects a colour"
        );
    }

    #[test]
    fn a_problem_is_an_error_at_its_place() {
        let problem = Problem {
            path: PathBuf::from("/c/settings.toml"),
            position: Some(place_at("a = 1\nb = ?\n", 10..11)),
            message: "bad".to_owned(),
        };
        assert_eq!(
            Diagnostic::from(&problem).short(std::path::Path::new("/c")),
            "settings.toml:2:5: error: bad"
        );
    }

    #[test]
    fn displays_whole_file_problems_without_a_position() {
        let problem = Problem {
            path: PathBuf::from("settings.toml"),
            position: None,
            message: "can't read: permission denied".to_owned(),
        };
        assert_eq!(
            problem.to_string(),
            "settings.toml: can't read: permission denied"
        );
    }

    #[test]
    fn positions_count_lines_and_characters_from_one() {
        let text = "a = 1\nbä = 2\n";
        assert_eq!(
            place_at(text, 0..1),
            Place {
                line: 1,
                column: 1,
                start: 0,
                end: 1,
                end_line: 1,
                end_column: 2
            }
        );
        assert_eq!(
            place_at(text, 4..5),
            Place {
                line: 1,
                column: 5,
                start: 4,
                end: 5,
                end_line: 1,
                end_column: 6
            }
        );
        // "ä" is two bytes but one column
        assert_eq!(
            place_at(text, 10..11),
            Place {
                line: 2,
                column: 4,
                start: 10,
                end: 11,
                end_line: 2,
                end_column: 5
            }
        );
        assert_eq!(
            place_at(text, 100..101),
            Place {
                line: 3,
                column: 1,
                start: 14,
                end: 14,
                end_line: 3,
                end_column: 1
            }
        );
    }
}
