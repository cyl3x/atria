//! The functions behind the `Strings` global, over plain values.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use atria_core::definition::Context;
use atria_core::fuzzy::{self, Tier};
use nucleo_matcher::{Matcher, Utf32Str};
use regex_lite::Regex;

/// How many compiled patterns are kept; a config uses a handful, so a full cache starts over.
const PATTERNS: usize = 256;

/// Compiled patterns by their text, `None` for one that doesn't parse.
#[derive(Debug, Default)]
pub struct Patterns(RefCell<HashMap<String, Option<Regex>>>);

impl Context for Patterns {}

/// What `Strings.filter` keeps between calls: the matcher's buffers.
#[derive(Debug, Default)]
pub struct Matching {
    matcher: RefCell<Matcher>,
    buffer: RefCell<Vec<char>>,
}

impl Context for Matching {}

impl Matching {
    /// The `items` that `query` lists, in their order: every item for a query without words.
    pub(crate) fn filter(&self, items: &[String], query: &str) -> Vec<String> {
        let text = query.trim();
        let pattern = fuzzy::pattern(text);
        if pattern.atoms.is_empty() {
            return items.to_vec();
        }
        let mut matcher = self.matcher.borrow_mut();
        let mut buffer = self.buffer.borrow_mut();
        items
            .iter()
            .filter(|item| {
                // a title that starts a word with the text is listed even where the fuzzy match,
                // which has its own rules for spaces and symbols, wouldn't: as the launcher does
                pattern
                    .score(Utf32Str::new(item, &mut buffer), &mut matcher)
                    .is_some()
                    || fuzzy::tier(item, text) != Tier::Fuzzy
            })
            .cloned()
            .collect()
    }
}

impl Patterns {
    /// `pattern` compiled, from the cache when it was compiled before.
    pub(crate) fn get(&self, pattern: &str) -> Option<Regex> {
        if let Some(known) = self.0.borrow().get(pattern) {
            return known.clone();
        }
        let compiled = Regex::new(pattern)
            .inspect_err(|error| tracing::warn!(pattern, %error, "a pattern that doesn't parse"))
            .ok();
        let mut patterns = self.0.borrow_mut();
        if patterns.len() >= PATTERNS {
            patterns.clear();
        }
        patterns.insert(pattern.to_owned(), compiled.clone());
        compiled
    }
}

/// The first group of `regex`'s first match in `text`, or the whole match when that group is
/// absent; empty when nothing matches.
pub(crate) fn capture(regex: Option<&Regex>, text: &str) -> String {
    let Some(captures) = regex.and_then(|regex| regex.captures(text)) else {
        return String::new();
    };
    captures
        .get(1)
        .or_else(|| captures.get(0))
        .map(|found| found.as_str().to_owned())
        .unwrap_or_default()
}

/// `text` cut at every `separator`; the whole text when the separator is empty.
pub(crate) fn split(text: &str, separator: &str) -> Vec<String> {
    if separator.is_empty() {
        return vec![text.to_owned()];
    }
    text.split(separator).map(str::to_owned).collect()
}

/// `value` with `decimals` digits after the point, clamped to 0 to 10.
pub(crate) fn number(value: f64, decimals: i32) -> String {
    let decimals = usize::try_from(decimals.clamp(0, 10)).unwrap_or(0);
    format!("{value:.decimals$}")
}

/// A size for people in binary units: whole bytes below 1024, then one decimal below 100 of a
/// unit and none above.
pub(crate) fn bytes(bytes: f64) -> String {
    if bytes.abs() < 1024.0 {
        return format!("{bytes:.0} B");
    }
    let mut value = bytes;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB", "PiB"] {
        if value.abs() < 1024.0 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    if value.abs() < 100.0 {
        format!("{value:.1} {unit}")
    } else {
        format!("{value:.0} {unit}")
    }
}

/// A duration for people, rounded to the second: `45 s`, `12 min`, `2 h 05 min`, `3 d 4 h`.
pub(crate) fn duration(span: Duration) -> String {
    let total = span.saturating_add(Duration::from_millis(500)).as_secs();
    let (days, hours, minutes) = (total / 86_400, total / 3_600 % 24, total / 60 % 60);
    match total {
        0..60 => format!("{total} s"),
        60..3_600 => format!("{minutes} min"),
        3_600..86_400 => format!("{hours} h {minutes:02} min"),
        _ => format!("{days} d {hours} h"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_filter_lists_what_the_launcher_lists_in_the_order_given() {
        let matching = Matching::default();
        let items = names(&[
            "Visual Studio Code",
            "Firefox",
            "GParted",
            "fire-extinguisher",
            "Übung",
        ]);
        let found = |query: &str| matching.filter(&items, query);
        assert_eq!(found(""), items);
        assert_eq!(found("   "), items);
        assert_eq!(found("ffx"), names(&["Firefox"]));
        assert_eq!(
            found("FIRE"),
            names(&["Firefox", "fire-extinguisher"]),
            "a prefix matches in any case"
        );
        assert_eq!(found("fire"), names(&["Firefox", "fire-extinguisher"]));
        assert_eq!(
            found("studio c"),
            names(&["Visual Studio Code"]),
            "a word start counts"
        );
        assert_eq!(found("ubung"), names(&["Übung"]), "accents fold");
        assert_eq!(found("!fire g"), names(&["GParted", "Übung"]));
        assert_eq!(found("^g"), names(&["GParted"]));
        assert_eq!(found("zzz"), Vec::<String>::new());
    }

    #[test]
    #[ignore = "measurement: a wall-clock budget, for a release build on an idle machine"]
    fn a_thousand_items_are_filtered_within_a_frame() {
        let matching = Matching::default();
        let items: Vec<String> = (0..1000)
            .map(|n| format!("Application number {n} for testing"))
            .collect();
        let start = std::time::Instant::now();
        let found = matching.filter(&items, "num 99 tst");
        let took = start.elapsed();
        assert_eq!(found.len(), 28);
        assert!(took < Duration::from_millis(16), "{took:?}");
    }

    #[test]
    fn patterns_match_capture_and_replace() {
        let patterns = Patterns::default();
        let firefox = patterns.get("(?i)^firefox").unwrap();
        assert!(firefox.is_match("Firefox"));
        assert_eq!(
            capture(patterns.get(r"(\d+)%").as_ref(), "volume 42%"),
            "42"
        );
        assert_eq!(capture(patterns.get(r"\d+").as_ref(), "a 7 b"), "7");
        assert_eq!(capture(patterns.get("(").as_ref(), "anything"), "");
        assert!(patterns.get("(").is_none());
    }

    #[test]
    fn the_pattern_cache_keeps_what_it_compiled_and_stays_bounded() {
        let patterns = Patterns::default();
        for n in 0..10 {
            patterns.get(&format!("a{n}"));
        }
        patterns.get("a0");
        assert_eq!(patterns.0.borrow().len(), 10);
        for n in 0..PATTERNS * 2 {
            patterns.get(&format!("b{n}"));
        }
        let kept = patterns.0.borrow().len();
        assert!((1..=PATTERNS).contains(&kept), "{kept}");
    }

    #[test]
    fn split_keeps_empty_parts_and_an_empty_separator_splits_nothing() {
        assert_eq!(split("a,,b", ","), ["a", "", "b"]);
        assert_eq!(split("a,b", ""), ["a,b"]);
    }

    #[test]
    fn numbers_bytes_and_durations_read_well() {
        assert_eq!(number(1.23456, 2), "1.23");
        assert_eq!(number(2.5, -1), "2");
        assert_eq!(bytes(512.0), "512 B");
        assert_eq!(bytes(1_468.0), "1.4 KiB");
        assert_eq!(bytes(50.0), "50 B");
        assert_eq!(bytes(1023.0), "1023 B");
        assert_eq!(bytes(1024.0), "1.0 KiB");
        assert_eq!(bytes(1024.0 * 1024.0), "1.0 MiB");
        assert_eq!(bytes(100.0 * 1024.0), "100 KiB");
        assert_eq!(bytes(99.0 * 1024.0), "99.0 KiB");
        assert_eq!(bytes(3.2 * 1024.0 * 1024.0 * 1024.0), "3.2 GiB");
        assert_eq!(bytes(312.0 * 1024.0 * 1024.0), "312 MiB");
        let secs = Duration::from_secs;
        assert_eq!(duration(secs(45)), "45 s");
        assert_eq!(duration(secs(12 * 60)), "12 min");
        assert_eq!(duration(secs(2 * 3600 + 5 * 60)), "2 h 05 min");
        assert_eq!(duration(secs(3 * 86_400 + 4 * 3600)), "3 d 4 h");
        assert_eq!(
            duration(Duration::from_millis(44_600)),
            "45 s",
            "rounds to a second"
        );
        assert_eq!(duration(Duration::MAX), "213503982334601 d 7 h");
    }
}
