//! [`Problem`]: something wrong in the settings file, with where it is. Problems never stop
//! loading; what to do with them (log, show) is the caller's.

use std::fmt;
use std::ops::Range;
use std::path::PathBuf;

/// Something wrong in a file the shell reads, such as a syntax error or a value of the wrong type.
///
/// Displays as `path:line:column: message`, or `path: message` without a position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The file, as the caller named it.
    pub path: PathBuf,
    /// Where in the file; `None` when the problem concerns the whole file, such as one that can't
    /// be read.
    pub position: Option<Position>,
    /// What's wrong, lowercase, without a trailing period.
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.position {
            Some(Position { line, column, .. }) => write!(
                f,
                "{}:{line}:{column}: {}",
                self.path.display(),
                self.message
            ),
            None => write!(f, "{}: {}", self.path.display(), self.message),
        }
    }
}

/// A position in a text file, 1-based. Columns count characters, not bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    /// The line, from 1.
    pub line: usize,
    /// The character in the line, from 1.
    pub column: usize,
    /// The first byte of what the position points at.
    pub start: usize,
    /// One past its last byte.
    pub end: usize,
}

impl Position {
    /// The position of the bytes `span` in `text`; a start past the end or inside a character
    /// counts as the end of the text.
    pub(crate) fn at(text: &str, span: Range<usize>) -> Self {
        let before = text.get(..span.start).unwrap_or(text);
        let line_start = before.rfind('\n').map_or(0, |newline| newline + 1);
        Self {
            line: before.matches('\n').count() + 1,
            column: before.get(line_start..).unwrap_or_default().chars().count() + 1,
            start: span.start,
            end: span.end,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_path_line_column_and_message() {
        let problem = Problem {
            path: PathBuf::from("/home/user/.config/atria/settings.toml"),
            position: Some(Position {
                line: 3,
                column: 14,
                start: 20,
                end: 27,
            }),
            message: "`accent` expects a colour".to_owned(),
        };
        assert_eq!(
            problem.to_string(),
            "/home/user/.config/atria/settings.toml:3:14: `accent` expects a colour"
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
            Position::at(text, 0..1),
            Position {
                line: 1,
                column: 1,
                start: 0,
                end: 1
            }
        );
        assert_eq!(
            Position::at(text, 4..5),
            Position {
                line: 1,
                column: 5,
                start: 4,
                end: 5
            }
        );
        // "ä" is two bytes but one column
        assert_eq!(
            Position::at(text, 10..11),
            Position {
                line: 2,
                column: 4,
                start: 10,
                end: 11
            }
        );
        assert_eq!(
            Position::at(text, 100..101),
            Position {
                line: 3,
                column: 1,
                start: 100,
                end: 101
            }
        );
    }
}
