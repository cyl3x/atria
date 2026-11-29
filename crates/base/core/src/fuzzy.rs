//! The launcher's way of matching a typed text against names: what `LaunchSearch` ranks by and
//! `Strings.filter` lists by.
//!
//! The text is split at spaces into words, and every word has to match. A word matches fuzzily
//! (`ffx` finds Firefox: its letters in order, closer together and at word starts scoring
//! better), without regard to case unless it has a capital, and with accents folded unless it
//! has one. `^word` anchors it to the start, `word$` to the end, `'word` makes it a substring,
//! `!word` excludes what matches it.

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};

/// The words of `text` as a pattern to score names against; no words match everything.
#[must_use]
pub fn pattern(text: &str) -> Pattern {
    Pattern::parse(text, CaseMatching::Smart, Normalization::Smart)
}

/// How well a title matches the text, best last in the derived order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// Neither: at most a fuzzy match.
    Fuzzy,
    /// The text starts a word of the title.
    WordPrefix,
    /// The title starts with the text.
    Prefix,
    /// The title is the text.
    Exact,
}

/// The characters of `text` in lower case.
pub fn lowered(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().flat_map(char::to_lowercase)
}

/// The tier of `title` against the trimmed `text` (never empty), by the title alone.
pub fn tier(title: &str, text: &str) -> Tier {
    if lowered(title).eq(lowered(text)) {
        return Tier::Exact;
    }
    if starts_with(title, text) {
        return Tier::Prefix;
    }
    let mut after_letter = false;
    for (offset, character) in title.char_indices() {
        let starts_word = character.is_alphanumeric() && !after_letter;
        after_letter = character.is_alphanumeric();
        if starts_word && starts_with(title.get(offset..).unwrap_or_default(), text) {
            return Tier::WordPrefix;
        }
    }
    Tier::Fuzzy
}

/// Whether `text` starts with `prefix`, case-insensitively.
fn starts_with(text: &str, prefix: &str) -> bool {
    let mut text = lowered(text);
    lowered(prefix).all(|expected| text.next() == Some(expected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_fall_into_tiers() {
        assert_eq!(tier("Firefox", "firefox"), Tier::Exact);
        assert_eq!(tier("Firefox Developer", "fire"), Tier::Prefix);
        assert_eq!(tier("platform_trunk", "trunk"), Tier::WordPrefix);
        assert_eq!(tier("Visual Studio Code", "studio c"), Tier::WordPrefix);
        assert_eq!(tier("GParted", "gpd"), Tier::Fuzzy);
        assert_eq!(tier("Übung", "übu"), Tier::Prefix);
        assert_eq!(tier("Mid-word", "word"), Tier::WordPrefix);
        assert_eq!(tier("Subword", "word"), Tier::Fuzzy);
    }

    #[test]
    fn a_text_with_words_has_atoms() {
        assert_eq!(pattern("fire fox").atoms.len(), 2);
        assert_eq!(pattern("  ").atoms.len(), 0);
    }
}
