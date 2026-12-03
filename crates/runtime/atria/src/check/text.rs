//! What `atria check` prints: [`human`] with the source lines as a compiler shows them, and
//! [`json`] for tools. The one-line form is [`atria_core::Diagnostic::short`].

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

use annotate_snippets::{AnnotationKind, Group, Level, Origin, Renderer, Snippet};
use atria_core::{Diagnostic, Label, Place, Severity, Span};
use serde_json::{Value, json};

use super::Checked;

/// The lints' guide, at the page of the version that prints the link.
const LINTS_GUIDE: &str = concat!(
    "https://github.com/cyl3x/atria/blob/v",
    env!("CARGO_PKG_VERSION"),
    "/docs/guide/lints.md"
);

/// The text of every file a diagnostic points into; `None` for one that can't be read.
type Sources = BTreeMap<PathBuf, Option<String>>;

fn relative(path: &Path, base: &Path) -> String {
    path.strip_prefix(base)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn read_sources(diagnostics: &[Diagnostic]) -> Sources {
    let mut sources = Sources::new();
    let spans = diagnostics.iter().flat_map(|diagnostic| {
        diagnostic
            .primary
            .iter()
            .chain(diagnostic.labels.iter().map(|label| &label.span))
    });
    for span in spans {
        if span.place.is_some() && !sources.contains_key(&span.path) {
            sources.insert(span.path.clone(), std::fs::read_to_string(&span.path).ok());
        }
    }
    sources
}

/// `diagnostics` the way a compiler prints them, paths relative to `base`, with ANSI styles when
/// `styled`. Diagnostics are separated by an empty line; a link to the lints' guide follows when
/// one of them is a lint.
#[must_use]
pub fn human(diagnostics: &[Diagnostic], base: &Path, styled: bool) -> String {
    let renderer = if styled {
        Renderer::styled()
    } else {
        Renderer::plain()
    };
    let sources = read_sources(diagnostics);
    let mut blocks: Vec<String> = diagnostics
        .iter()
        .map(|diagnostic| renderer.render(&[group(diagnostic, base, &sources)]))
        .collect();
    if diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code.is_some())
    {
        blocks.push(format!("For more about the lints, see {LINTS_GUIDE}"));
    }
    blocks.join("\n\n")
}

/// The text of `span`'s file and its byte range, when the file is there and the bytes are a
/// range of it. The range leaves out trailing space: the compiler's span of an element name
/// has the space after it.
fn snippet_source<'a>(span: &Span, sources: &'a Sources) -> Option<(&'a str, Range<usize>)> {
    let place = span.place?;
    let text = sources.get(&span.path)?.as_deref()?;
    let covered = text.get(place.start..place.end)?;
    let trimmed = covered.trim_end();
    let end = if trimmed.is_empty() {
        place.end
    } else {
        place.start + trimmed.len()
    };
    Some((text, place.start..end))
}

fn group<'a>(diagnostic: &'a Diagnostic, base: &Path, sources: &'a Sources) -> Group<'a> {
    let level = match diagnostic.severity {
        Severity::Error => Level::ERROR,
        Severity::Warning => Level::WARNING,
    };
    let mut title = level.primary_title(diagnostic.message.as_str());
    if let Some(code) = diagnostic.code {
        title = title.id(code);
    }
    let mut group = Group::with_title(title);
    let mut notes: Vec<String> = diagnostic.notes.clone();
    let mut others: Vec<&Label> = Vec::new();
    if let Some(primary) = &diagnostic.primary {
        let rel = relative(&primary.path, base);
        let own = diagnostic
            .labels
            .iter()
            .find(|label| label.span == *primary)
            .map(|label| label.text.clone());
        match (snippet_source(primary, sources), primary.place) {
            (Some((text, range)), _) => {
                let mut annotation = AnnotationKind::Primary.span(range);
                if let Some(text) = own {
                    annotation = annotation.label(text);
                }
                let mut snippet = Snippet::source(text)
                    .path(rel.clone())
                    .annotation(annotation);
                for label in &diagnostic.labels {
                    if label.span == *primary {
                        continue;
                    }
                    match snippet_source(&label.span, sources) {
                        Some((_, other)) if label.span.path == primary.path => {
                            snippet = snippet.annotation(
                                AnnotationKind::Context
                                    .span(other)
                                    .label(label.text.as_str()),
                            );
                        }
                        _ => others.push(label),
                    }
                }
                group = group.element(snippet);
            }
            (None, Some(place)) => {
                group = group.element(Origin::path(rel).line(place.line).char_column(place.column));
                others.extend(
                    diagnostic
                        .labels
                        .iter()
                        .filter(|label| label.span != *primary),
                );
            }
            (None, None) => {
                group = group.element(Origin::path(rel));
                others.extend(
                    diagnostic
                        .labels
                        .iter()
                        .filter(|label| label.span != *primary),
                );
            }
        }
    } else {
        others.extend(&diagnostic.labels);
    }
    for label in others {
        match snippet_source(&label.span, sources) {
            Some((text, range)) => {
                group = group.element(
                    Snippet::source(text)
                        .path(relative(&label.span.path, base))
                        .annotation(
                            AnnotationKind::Context
                                .span(range)
                                .label(label.text.as_str()),
                        ),
                );
            }
            None => notes.push(unplaced(label, base)),
        }
    }
    for note in notes {
        group = group.element(Level::NOTE.message(note));
    }
    if let Some(help) = &diagnostic.help {
        group = group.element(Level::HELP.message(help.as_str()));
    }
    group
}

/// A label that can't be drawn, as a note.
fn unplaced(label: &Label, base: &Path) -> String {
    let rel = relative(&label.span.path, base);
    match label.span.place {
        Some(Place { line, column, .. }) => format!("{}: {rel}:{line}:{column}", label.text),
        None => format!("{}: {rel}", label.text),
    }
}

/// The check as one line of JSON: `version`, `diagnostics`, and `stats`, which is `null` unless
/// the check measured.
///
/// Each diagnostic has `level`, `code` and `url` (both `null` unless a lint), `message`, `spans`
/// (the primary one first; paths absolute, positions `null` for a file as a whole) and `children`
/// (the notes, then the help). `stats` follows the IPC's stats types, which change without a
/// version bump.
#[must_use]
pub fn json(checked: &Checked) -> String {
    let stats = checked.measured.as_ref().map(|measured| {
        json!({
            "config": measured.config,
            "windows": measured.windows,
        })
    });
    json!({
        "version": 1,
        "diagnostics": checked.diagnostics.iter().map(diagnostic_json).collect::<Vec<_>>(),
        "stats": stats,
    })
    .to_string()
}

fn diagnostic_json(diagnostic: &Diagnostic) -> Value {
    let level = match diagnostic.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    let primary_label = |span: &Span| {
        diagnostic
            .labels
            .iter()
            .find(|label| label.span == *span)
            .map(|label| label.text.as_str())
    };
    let mut spans: Vec<Value> = Vec::new();
    if let Some(primary) = &diagnostic.primary {
        spans.push(span_json(primary, true, primary_label(primary)));
    }
    spans.extend(
        diagnostic
            .labels
            .iter()
            .filter(|label| Some(&label.span) != diagnostic.primary.as_ref())
            .map(|label| span_json(&label.span, false, Some(&label.text))),
    );
    let mut children: Vec<Value> = diagnostic
        .notes
        .iter()
        .map(|note| json!({ "level": "note", "message": note }))
        .collect();
    children.extend(
        diagnostic
            .help
            .iter()
            .map(|help| json!({ "level": "help", "message": help })),
    );
    json!({
        "level": level,
        "code": diagnostic.code,
        "url": diagnostic.code.map(|code| format!("{LINTS_GUIDE}#{code}")),
        "message": diagnostic.message,
        "spans": spans,
        "children": children,
    })
}

fn span_json(span: &Span, primary: bool, label: Option<&str>) -> Value {
    let path = std::path::absolute(&span.path).unwrap_or_else(|_| span.path.clone());
    let place = span.place;
    json!({
        "file_name": path.to_string_lossy(),
        "byte_start": place.map(|place| place.start),
        "byte_end": place.map(|place| place.end),
        "line_start": place.map(|place| place.line),
        "column_start": place.map(|place| place.column),
        "line_end": place.map(|place| place.end_line),
        "column_end": place.map(|place| place.end_column),
        "is_primary": primary,
        "label": label,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(path: &Path, text: &str, needle: &str) -> Span {
        let start = text.find(needle).unwrap();
        let end = start + needle.len();
        let before = text.get(..start).unwrap();
        let end_before = text.get(..end).unwrap();
        let line_of = |before: &str| before.matches('\n').count() + 1;
        let column_of = |before: &str| {
            before
                .rsplit('\n')
                .next()
                .map_or(1, |line| line.chars().count() + 1)
        };
        Span {
            path: path.to_owned(),
            place: Some(Place {
                start,
                end,
                line: line_of(before),
                column: column_of(before),
                end_line: line_of(end_before),
                end_column: column_of(end_before),
            }),
        }
    }

    const SOURCE: &str = "first\n    Timer { interval: 1s; }\nthird ä\n";

    fn file() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shell.slint");
        std::fs::write(&path, SOURCE).unwrap();
        (dir, path)
    }

    #[test]
    fn a_place_shows_its_line_labels_note_and_help() {
        let (dir, path) = file();
        let timer = span(&path, SOURCE, "Timer");
        let lint = Diagnostic {
            code: Some("timer-while-hidden"),
            ..Diagnostic::warning("a `Timer` runs while window `Panel` is hidden")
                .at(timer.clone())
                .label(timer, "wakes the shell each interval")
                .label(span(&path, SOURCE, "third"), "also here")
                .note("a hidden window still wakes")
                .help("bind `running` to `Surface.shown`")
        };
        let text = human(&[lint], dir.path(), false);
        let (body, footer) = text.split_once("\n\n").unwrap();
        assert_eq!(
            body,
            "warning[timer-while-hidden]: a `Timer` runs while window `Panel` is hidden\n \
             --> shell.slint:2:5\n  \
             |\n\
             2 |     Timer { interval: 1s; }\n  \
             |     ^^^^^ wakes the shell each interval\n\
             3 | third ä\n  \
             | ----- also here\n  \
             |\n  \
             = note: a hidden window still wakes\n  \
             = help: bind `running` to `Surface.shown`"
        );
        assert_eq!(
            footer,
            format!("For more about the lints, see {LINTS_GUIDE}")
        );
    }

    #[test]
    fn a_file_only_and_a_fileless_diagnostic_print_without_source_lines() {
        let (dir, path) = file();
        let text = human(
            &[
                Diagnostic::error("`shell.slint` is missing").at(Span { path, place: None }),
                Diagnostic::error("the check can't set up").note("no display"),
            ],
            dir.path(),
            false,
        );
        assert_eq!(
            text,
            "error: `shell.slint` is missing\n--> shell.slint\n\n\
             error: the check can't set up\n |\n = note: no display"
        );
    }

    #[test]
    fn an_unreadable_file_and_a_span_off_the_text_print_their_place_only() {
        let (dir, path) = file();
        let gone = Span {
            path: dir.path().join("gone.slint"),
            place: span(&path, SOURCE, "Timer").place,
        };
        let mut past = span(&path, SOURCE, "Timer");
        past.place = past.place.map(|place| Place {
            start: 1000,
            end: 1005,
            ..place
        });
        // the second byte of "ä" is not a boundary
        let mut inside = span(&path, SOURCE, "ä");
        inside.place = inside.place.map(|place| Place {
            start: place.start + 1,
            end: place.end + 1,
            ..place
        });
        for at in [gone, past, inside] {
            let text = human(&[Diagnostic::error("msg").at(at)], dir.path(), false);
            assert!(text.contains("-->"), "{text}");
            assert!(!text.contains("| "), "{text}");
        }
    }

    #[test]
    fn a_span_does_not_underline_the_space_after_it() {
        let (dir, path) = file();
        let mut at = span(&path, SOURCE, "Timer");
        at.place = at.place.map(|place| Place {
            end: place.end + 1,
            ..place
        });
        let text = human(&[Diagnostic::error("msg").at(at)], dir.path(), false);
        assert!(text.ends_with("     ^^^^^"), "{text}");
    }

    #[test]
    fn a_zero_width_span_prints() {
        let (dir, path) = file();
        let mut at = span(&path, SOURCE, "Timer");
        at.place = at.place.map(|place| Place {
            end: place.start,
            end_column: place.column,
            ..place
        });
        let text = human(&[Diagnostic::error("msg").at(at)], dir.path(), false);
        assert!(text.contains("Timer { interval"), "{text}");
    }

    #[test]
    fn a_label_that_cannot_be_drawn_becomes_a_note() {
        let (dir, path) = file();
        let gone = dir.path().join("gone.slint");
        let text = human(
            &[Diagnostic::error("msg")
                .at(span(&path, SOURCE, "Timer"))
                .label(
                    Span {
                        path: gone,
                        place: span(&path, SOURCE, "third").place,
                    },
                    "also declared here",
                )],
            dir.path(),
            false,
        );
        assert!(
            text.contains("= note: also declared here: gone.slint:3:1"),
            "{text}"
        );
    }

    #[test]
    fn json_has_the_spans_children_and_url_of_a_lint() {
        let (_dir, path) = file();
        let timer = span(&path, SOURCE, "Timer");
        let lint = Diagnostic {
            code: Some("rate-overridden"),
            ..Diagnostic::warning("`System.memory-every(3s)` has no effect")
                .at(timer.clone())
                .label(timer, "this one")
                .label(span(&path, SOURCE, "third"), "asks every 2 s")
                .note("the shortest interval wins")
                .help("ask the same interval everywhere")
        };
        let checked = Checked {
            dir: path.parent().unwrap().to_owned(),
            diagnostics: vec![lint, Diagnostic::error("no file")],
            measured: None,
        };
        let document: Value = serde_json::from_str(&json(&checked)).unwrap();
        assert_eq!(document["version"], 1);
        assert_eq!(document["stats"], Value::Null);
        let [lint, error] = document["diagnostics"].as_array().unwrap().as_slice() else {
            panic!("{document}");
        };
        assert_eq!(lint["level"], "warning");
        assert_eq!(lint["code"], "rate-overridden");
        assert_eq!(lint["url"], format!("{LINTS_GUIDE}#rate-overridden"));
        let spans = lint["spans"].as_array().unwrap();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0]["is_primary"], true);
        assert_eq!(spans[0]["label"], "this one");
        assert_eq!(spans[0]["line_start"], 2);
        assert_eq!(spans[0]["column_start"], 5);
        assert_eq!(spans[0]["column_end"], 10);
        assert_eq!(spans[1]["is_primary"], false);
        assert_eq!(spans[1]["label"], "asks every 2 s");
        assert_eq!(
            lint["children"],
            json!([
                { "level": "note", "message": "the shortest interval wins" },
                { "level": "help", "message": "ask the same interval everywhere" },
            ])
        );
        assert_eq!(error["code"], Value::Null);
        assert_eq!(error["url"], Value::Null);
        assert_eq!(error["spans"], json!([]));
    }

    #[test]
    fn json_has_null_positions_for_a_whole_file() {
        let (_dir, path) = file();
        let checked = Checked {
            dir: path.parent().unwrap().to_owned(),
            diagnostics: vec![Diagnostic::error("msg").at(Span { path, place: None })],
            measured: None,
        };
        let document: Value = serde_json::from_str(&json(&checked)).unwrap();
        let span = &document["diagnostics"][0]["spans"][0];
        assert_eq!(span["line_start"], Value::Null);
        assert_eq!(span["byte_start"], Value::Null);
        assert_eq!(span["is_primary"], true);
    }

    #[test]
    fn json_of_a_checked_lint_fixture_has_both_reads_its_note_and_its_help() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tests/configs/lint-rate-overridden");
        let checked = crate::Shell::builder()
            .config_dir(&dir)
            .build()
            .unwrap()
            .check()
            .unwrap();
        let document: Value = serde_json::from_str(&json(&checked)).unwrap();
        let first = &document["diagnostics"][0];
        assert_eq!(first["code"], "rate-overridden");
        assert_eq!(first["url"], format!("{LINTS_GUIDE}#rate-overridden"));
        assert_eq!(first["message"], "`System.memory-every(3s)` has no effect");
        let spans = first["spans"].as_array().unwrap();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0]["is_primary"], true);
        assert_eq!(spans[1]["label"], "asks every 2 s");
        let levels: Vec<&Value> = first["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|child| &child["level"])
            .collect();
        assert_eq!(levels, ["note", "help"]);
    }
}
