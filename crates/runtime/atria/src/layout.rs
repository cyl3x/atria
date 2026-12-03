//! How the command line's reports are laid out: `msg stats` with its `--watch` and `--sample`,
//! and `check --stats`. A report is sections, each a heading with an optional note, then lines or
//! a table whose columns align, text on the left and numbers on the right. Styled with ANSI
//! escapes only when asked: on a terminal, and without `NO_COLOR` ([`styled`]).

use std::fmt::Write as _;
use std::io::IsTerminal;

/// Bold and underlined, as clap writes its headings.
const HEADING: &str = "\x1b[1;4m";
/// Bold, for a table's column names.
const HEADER: &str = "\x1b[1m";
/// Dim, for a heading's note.
const NOTE: &str = "\x1b[2m";
const RESET: &str = "\x1b[0m";

/// Whether `stream` gets styles: a terminal, and `NO_COLOR` unset or empty
/// (<https://no-color.org>).
pub(crate) fn styled(stream: &impl IsTerminal) -> bool {
    stream.is_terminal() && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
}

/// Microseconds as `us`, `ms` or `s`, rounded to one decimal.
#[expect(
    clippy::cast_precision_loss,
    reason = "microseconds of a sample, far below 2^53"
)]
pub(crate) fn micros(value: u64) -> String {
    micros_f(value as f64)
}

/// [`micros`] for a rate, which has a fraction.
pub(crate) fn micros_f(value: f64) -> String {
    if value >= 1_000_000.0 {
        format!("{:.1} s", value / 1_000_000.0)
    } else if value >= 1_000.0 {
        format!("{:.1} ms", value / 1_000.0)
    } else {
        format!("{value:.0} us")
    }
}

/// Where a column's cells sit: text on the left, numbers on the right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Align {
    Left,
    Right,
}

/// A report being written: sections one after another, a blank line between them.
#[derive(Debug)]
pub(crate) struct Report {
    text: String,
    styled: bool,
}

impl Report {
    pub(crate) fn new(styled: bool) -> Self {
        Self {
            text: String::new(),
            styled,
        }
    }

    /// Starts a section: `title`, and beside it `note`, which says what the numbers mean.
    pub(crate) fn section(&mut self, title: &str, note: &str) {
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.paint(HEADING, title);
        if !note.is_empty() {
            self.text.push_str("   ");
            self.paint(NOTE, note);
        }
        self.text.push('\n');
    }

    /// A line of the current section, indented.
    pub(crate) fn line(&mut self, line: &str) {
        let _infallible = writeln!(self.text, "  {line}");
    }

    /// `rows` as columns, each as wide as its widest cell, under `header` when there is one; a
    /// column that is empty in every row and the header is left out. `none` for no rows.
    pub(crate) fn table<const N: usize>(
        &mut self,
        header: Option<[&str; N]>,
        align: [Align; N],
        rows: &[[String; N]],
    ) {
        if rows.is_empty() {
            self.line("none");
            return;
        }
        let header = header.map(|names| names.map(str::to_owned));
        let mut widths = [0; N];
        for row in header.iter().chain(rows) {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(cell.chars().count());
            }
        }
        if let Some(header) = &header {
            let line = Self::row(header, &widths, &align);
            self.text.push_str("  ");
            self.paint(HEADER, &line);
            self.text.push('\n');
        }
        for row in rows {
            let line = Self::row(row, &widths, &align);
            self.line(&line);
        }
    }

    /// The report, without a trailing newline.
    pub(crate) fn finish(mut self) -> String {
        self.text.truncate(self.text.trim_end().len());
        self.text
    }

    fn row<const N: usize>(cells: &[String; N], widths: &[usize; N], align: &[Align; N]) -> String {
        let mut line = String::new();
        for ((cell, width), align) in cells.iter().zip(widths).zip(align) {
            if *width == 0 {
                continue;
            }
            if !line.is_empty() {
                line.push_str("  ");
            }
            let _infallible = match align {
                Align::Left => write!(line, "{cell:<width$}"),
                Align::Right => write!(line, "{cell:>width$}"),
            };
        }
        line.truncate(line.trim_end().len());
        line
    }

    fn paint(&mut self, style: &str, text: &str) {
        if self.styled {
            let _infallible = write!(self.text, "{style}{text}{RESET}");
        } else {
            self.text.push_str(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> [[String; 3]; 2] {
        [
            ["icons".into(), "40".into(), "1.0 MB".into()],
            ["font families".into(), "124".into(), String::new()],
        ]
    }

    #[test]
    fn columns_align_text_left_and_numbers_right() {
        let mut report = Report::new(false);
        report.section("Caches", "");
        report.table(
            Some(["NAME", "ENTRIES", "DECODED"]),
            [Align::Left, Align::Right, Align::Right],
            &rows(),
        );
        assert_eq!(
            report.finish(),
            "Caches\n\
             \x20 NAME           ENTRIES  DECODED\n\
             \x20 icons               40   1.0 MB\n\
             \x20 font families      124"
        );
    }

    #[test]
    fn sections_are_apart_and_a_table_without_rows_says_none() {
        let mut report = Report::new(false);
        report.section("Process", "since start");
        report.line("uptime  2m 14s");
        report.section("Caches", "");
        report.table::<1>(None, [Align::Left], &[]);
        assert_eq!(
            report.finish(),
            "Process   since start\n  uptime  2m 14s\n\nCaches\n  none"
        );
    }

    #[test]
    fn an_empty_column_takes_no_room() {
        let mut report = Report::new(false);
        report.table(
            None,
            [Align::Left, Align::Left, Align::Right],
            &[["a".into(), String::new(), "1".into()]],
        );
        assert_eq!(report.finish(), "  a  1");
    }

    #[test]
    fn styles_are_written_only_when_asked() {
        let write = |styled| {
            let mut report = Report::new(styled);
            report.section("Caches", "what is decoded");
            report.table(
                Some(["NAME", "ENTRIES", "DECODED"]),
                [Align::Left; 3],
                &rows(),
            );
            report.finish()
        };
        let plain = write(false);
        assert!(!plain.contains('\x1b'), "{plain}");
        let styled = write(true);
        assert!(
            styled.starts_with("\x1b[1;4mCaches\x1b[0m   \x1b[2mwhat is decoded\x1b[0m\n"),
            "{styled}"
        );
        assert!(styled.contains("  \x1b[1mNAME"), "{styled}");
        // the cells line up as in the plain text: styles go around whole lines
        let strip = |text: &str| {
            [HEADING, HEADER, NOTE, RESET]
                .iter()
                .fold(text.to_owned(), |text, code| text.replace(code, ""))
        };
        assert_eq!(strip(&styled), plain);
    }
}
