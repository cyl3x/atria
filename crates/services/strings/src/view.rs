//! What the `Strings` global declares: its functions, which the UI thread answers at once.

use atria_core::definition::{Function, Project, Query, View};

use crate::text::{self, Matching, Patterns};

/// Text and number functions for bindings, which Slint's expressions lack. Patterns are regular
/// expressions in Rust's syntax; one that doesn't parse matches nothing. Always there; nothing
/// starts when a config imports `Strings`.
#[derive(Debug, Clone, Default, PartialEq, Eq, View)]
#[view(global = "Strings")]
pub struct StringsView {}

/// What the service publishes: nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StringsState;

impl Project<StringsState> for StringsView {
    fn project(_state: &StringsState, (): &()) -> Self {
        Self {}
    }
}

/// Whether `pattern` matches somewhere in `text`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = bool)]
pub struct Matches {
    /// The regular expression.
    pattern: String,
    /// The text to search.
    text: String,
}

/// `text` with every match of `pattern` replaced by `with`, where `$1` names a group.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Replace {
    /// The regular expression.
    pattern: String,
    /// The text to change.
    text: String,
    /// The replacement.
    with: String,
}

/// The first group of `pattern`'s first match in `text`, or the whole match when the pattern
/// has no group; empty when nothing matches.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Capture {
    /// The regular expression.
    pattern: String,
    /// The text to search.
    text: String,
}

/// `text` cut at every `separator`; the whole text when the separator is empty.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Vec<String>)]
pub struct Split {
    /// The text to cut.
    text: String,
    /// Where to cut it.
    separator: String,
}

/// The index of the first of `patterns` that matches somewhere in `text`; -1 when none does.
/// A pattern that doesn't parse matches nothing.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = i32)]
pub struct FirstMatch {
    /// The regular expressions.
    patterns: Vec<String>,
    /// The text to search.
    text: String,
}

/// The `items` that match `query`, in their order, by the rule `LaunchSearch` lists by.
///
/// The query is split at spaces into words, and every word has to match an item. A word matches
/// fuzzily, its letters in order (`ffx` finds `Firefox`). Case is ignored unless the word has a
/// capital, and so are accents unless it has one. An item that starts with the query, or has a
/// word that starts with it, matches whatever its characters. `^word` has to start the item,
/// `word$` end it, `'word` has to be in it as it is, and `!word` has to not match. An empty query,
/// or one of spaces, answers all `items`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Vec<String>)]
pub struct Filter {
    /// The texts to choose from.
    items: Vec<String>,
    /// What the user typed.
    query: String,
}

/// `items` with `separator` between them.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Join {
    /// The pieces.
    items: Vec<String>,
    /// What goes between them.
    separator: String,
}

/// `text` without whitespace at either end.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Trim {
    /// The text.
    text: String,
}

/// `text` in lower case.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Lower {
    /// The text.
    text: String,
}

/// `text` in upper case.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Upper {
    /// The text.
    text: String,
}

/// `value` with `decimals` digits after the point, from 0 to 10. A NaN or an infinity is 0.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Number {
    /// The number to write.
    value: f64,
    /// How many digits follow the point.
    decimals: i32,
}

/// A size in bytes for people: `512 B`, `1.4 KiB`, `3.2 GiB`. A NaN or an infinity is `0 B`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Bytes {
    /// The size.
    bytes: f64,
}

/// A duration for people, rounded to the second: `45 s`, `12 min`, `2 h 05 min`, `3 d 4 h`.
/// `Strings.duration(7500s)` is `2 h 05 min`. A negative one answers empty.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Duration {
    /// The duration.
    d: std::time::Duration,
}

/// A position as Slint's `int`; -1 for none.
fn index(position: Option<usize>) -> i32 {
    position
        .and_then(|position| i32::try_from(position).ok())
        .unwrap_or(-1)
}

/// A number that is finite; 0 otherwise.
fn finite(number: f64) -> f64 {
    if number.is_finite() { number } else { 0.0 }
}

impl Function<Patterns> for Matches {
    fn answer(&self, patterns: &Patterns) -> bool {
        patterns
            .get(&self.pattern)
            .is_some_and(|regex| regex.is_match(&self.text))
    }
}

impl Function<Patterns> for Replace {
    fn answer(&self, patterns: &Patterns) -> String {
        match patterns.get(&self.pattern) {
            Some(regex) => regex
                .replace_all(&self.text, self.with.as_str())
                .into_owned(),
            None => self.text.clone(),
        }
    }
}

impl Function<Patterns> for Capture {
    fn answer(&self, patterns: &Patterns) -> String {
        text::capture(patterns.get(&self.pattern).as_ref(), &self.text)
    }
}

impl Function for Split {
    fn answer(&self, (): &()) -> Vec<String> {
        text::split(&self.text, &self.separator)
    }
}

impl Function<Patterns> for FirstMatch {
    fn answer(&self, patterns: &Patterns) -> i32 {
        index(self.patterns.iter().position(|pattern| {
            patterns
                .get(pattern)
                .is_some_and(|regex| regex.is_match(&self.text))
        }))
    }
}

impl Function<Matching> for Filter {
    fn answer(&self, matching: &Matching) -> Vec<String> {
        matching.filter(&self.items, &self.query)
    }
}

impl Function for Join {
    fn answer(&self, (): &()) -> String {
        self.items.join(&self.separator)
    }
}

impl Function for Trim {
    fn answer(&self, (): &()) -> String {
        self.text.trim().to_owned()
    }
}

impl Function for Lower {
    fn answer(&self, (): &()) -> String {
        self.text.to_lowercase()
    }
}

impl Function for Upper {
    fn answer(&self, (): &()) -> String {
        self.text.to_uppercase()
    }
}

impl Function for Number {
    fn answer(&self, (): &()) -> String {
        text::number(finite(self.value), self.decimals)
    }
}

impl Function for Bytes {
    fn answer(&self, (): &()) -> String {
        text::bytes(finite(self.bytes))
    }
}

impl Function for Duration {
    fn answer(&self, (): &()) -> String {
        text::duration(self.d)
    }
}

#[cfg(test)]
mod tests {
    use atria_core::definition::{Callable, Service as _, Value};

    use super::*;
    use crate::Strings;

    fn text(text: &str) -> String {
        text.to_owned()
    }

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| text(item)).collect()
    }

    #[test]
    fn list_functions_find_and_join() {
        let patterns = Patterns::default();
        let first = |input: &str| {
            FirstMatch {
                patterns: list(&["^foo", "(", "bar$"]),
                text: text(input),
            }
            .answer(&patterns)
        };
        assert_eq!(first("foobar"), 0);
        assert_eq!(first("a bar"), 2);
        assert_eq!(first("none"), -1);
        assert_eq!(
            Join {
                items: list(&["a", "b"]),
                separator: text(", ")
            }
            .answer(&()),
            "a, b"
        );
        assert_eq!(index(None), -1);
        assert_eq!(index(Some(3)), 3);
    }

    #[test]
    fn text_functions_answer_with_text_and_lists() {
        let patterns = Patterns::default();
        assert!(
            Matches {
                pattern: text("^a"),
                text: text("abc")
            }
            .answer(&patterns)
        );
        assert!(
            !Matches {
                pattern: text("^b"),
                text: text("abc")
            }
            .answer(&patterns)
        );
        assert_eq!(
            Capture {
                pattern: text(r"(\d+)%"),
                text: text("volume 42%")
            }
            .answer(&patterns),
            "42"
        );
        assert_eq!(
            Filter {
                items: list(&["Firefox", "GParted"]),
                query: text("fire")
            }
            .answer(&Matching::default()),
            list(&["Firefox"])
        );
        assert_eq!(Lower { text: text("AbÇ") }.answer(&()), "abç");
        assert_eq!(Upper { text: text("AbÇ") }.answer(&()), "ABÇ");
        assert_eq!(
            Replace {
                pattern: text(r"(\d)"),
                text: text("a1b2"),
                with: text("<$1>")
            }
            .answer(&patterns),
            "a<1>b<2>"
        );
        assert_eq!(
            Split {
                text: text("a,b"),
                separator: text(",")
            }
            .answer(&()),
            list(&["a", "b"])
        );
        assert_eq!(Bytes { bytes: 1_468.0 }.answer(&()), "1.4 KiB");
        let duration = |seconds: u64| {
            Duration {
                d: std::time::Duration::from_secs(seconds),
            }
            .answer(&())
        };
        assert_eq!(duration(45), "45 s");
        assert_eq!(duration(2 * 3600 + 5 * 60), "2 h 05 min");
        assert_eq!(
            Replace {
                pattern: text("("),
                text: text("kept"),
                with: text("x")
            }
            .answer(&patterns),
            "kept",
            "a pattern that doesn't parse changes nothing"
        );
        assert_eq!(
            Number {
                value: f64::NAN,
                decimals: 2
            }
            .answer(&()),
            "0.00"
        );
    }

    #[test]
    fn a_negative_duration_is_refused_before_the_function_runs() {
        let definition = Strings::definition();
        let global = &definition.globals[0];
        let Some(Callable::Function(duration)) = global.callable("duration") else {
            panic!("duration is a function");
        };
        let contexts = global.contexts();
        assert!(
            duration
                .call(&contexts, &[Value::Number(-1000.0)], 1.0)
                .is_err()
        );
        assert_eq!(
            duration.call(&contexts, &[Value::Number(7_500_000.0)], 1.0),
            Ok(Value::from("2 h 05 min"))
        );
    }
}
