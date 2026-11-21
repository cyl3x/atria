//! Text from outside, made safe to lay out and show: bounded in length and without the characters
//! that change how what's around it reads.
//!
//! Every service that shows text another program or the air chose (a notification's summary, a
//! track's title, an access point's name, a window's title) passes it through here where it
//! enters, on the services thread, before it is published. The limits are named constants so
//! every service uses the same ones.

/// The longest name, title, label or identifier shown, in characters.
pub const MAX_NAME_CHARS: usize = 256;

/// The longest body or tooltip, in characters (4 KiB of ASCII).
pub const MAX_TEXT_CHARS: usize = 4096;

/// The most actions a notification keeps.
pub const MAX_ACTIONS: usize = 8;

/// The most entries a menu keeps, nested ones included.
pub const MAX_MENU_ENTRIES: usize = 300;

/// The most items of a list of names, such as a track's artists.
pub const MAX_LIST_ITEMS: usize = 32;

/// Characters that reorder or isolate text around them: the embeddings and overrides
/// U+202A to U+202E, the isolates U+2066 to U+2069, the marks U+200E, U+200F and U+061C.
fn is_bidi(character: char) -> bool {
    matches!(
        character,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
    )
}

fn is_kept(character: char) -> bool {
    matches!(character, '\n' | '\t') || !(character.is_control() || is_bidi(character))
}

/// `text` cut to at most `max_chars` characters (never inside one) and without control
/// characters other than newline and tab, and without the bidirectional controls.
///
/// Removed characters don't count towards the limit. A text that needs no change comes back as it
/// is, and one that is cut is never copied whole: only what is kept. Use it for bodies and other text that may span lines; for a name or
/// a title use [`bounded_line`].
#[must_use]
pub fn bounded<T: AsRef<str> + Into<String>>(text: T, max_chars: usize) -> String {
    let chars = text.as_ref();
    // the bytes bound the characters: a short enough, clean text is the common case
    if chars.len() <= max_chars && chars.chars().all(is_kept) {
        return text.into();
    }
    chars
        .chars()
        .filter(|&c| is_kept(c))
        .take(max_chars)
        .collect()
}

/// Like [`bounded`], for text that belongs on one line (a name, a title, a label, an SSID):
/// newlines and tabs become spaces.
#[must_use]
pub fn bounded_line(text: impl Into<String>, max_chars: usize) -> String {
    let text = text.into();
    if text.len() <= max_chars
        && text
            .chars()
            .all(|c| is_kept(c) && !matches!(c, '\n' | '\t'))
    {
        return text;
    }
    text.chars()
        .filter(|&c| is_kept(c))
        .map(|c| if matches!(c, '\n' | '\t') { ' ' } else { c })
        .take(max_chars)
        .collect()
}

/// [`bounded_line`] of bytes that may not be UTF-8 (an SSID), read as lossy UTF-8.
#[must_use]
pub fn bounded_line_lossy(bytes: &[u8], max_chars: usize) -> String {
    bounded_line(String::from_utf8_lossy(bytes), max_chars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_short_text_is_unchanged() {
        assert_eq!(bounded("a\nb\tc é", 100), "a\nb\tc é");
        assert_eq!(bounded_line("Wi-Fi é", 100), "Wi-Fi é");
    }

    #[test]
    fn text_is_cut_on_a_character_boundary() {
        let long = "é".repeat(1000);
        let cut = bounded(long, 10);
        assert_eq!(cut.chars().count(), 10);
        assert_eq!(cut.len(), 20);
        assert_eq!(bounded("日本語", 2), "日本");
        assert_eq!(bounded("abc", 0), "");
        let megabytes = "x".repeat(5 << 20);
        assert_eq!(bounded(megabytes, MAX_TEXT_CHARS).len(), MAX_TEXT_CHARS);
    }

    #[test]
    fn controls_and_bidi_characters_are_removed_every_one() {
        let controls = (0_u32..0x20)
            .chain(0x7F..0xA0)
            .filter_map(char::from_u32)
            .filter(|c| !matches!(c, '\n' | '\t'));
        let bidi = ('\u{202A}'..='\u{202E}')
            .chain('\u{2066}'..='\u{2069}')
            .chain(['\u{200E}', '\u{200F}', '\u{061C}']);
        for character in controls.chain(bidi) {
            let dirty = format!("a{character}b");
            assert_eq!(bounded(dirty.clone(), 10), "ab", "{character:?}");
            assert_eq!(bounded_line(dirty, 10), "ab", "{character:?}");
        }
        // other invisible and ordinary characters stay
        assert_eq!(bounded("a\u{200B}b\u{FE0F}", 10), "a\u{200B}b\u{FE0F}");
    }

    #[test]
    fn removed_characters_do_not_count_towards_the_limit() {
        assert_eq!(bounded("\u{202E}\u{202E}abc", 3), "abc");
    }

    #[test]
    fn a_line_has_no_line_breaks() {
        assert_eq!(bounded("a\nb\tc", 10), "a\nb\tc");
        assert_eq!(bounded_line("a\nb\tc\r\n", 10), "a b c ");
    }

    #[test]
    fn bytes_that_are_not_utf8_are_read_lossily_and_bounded() {
        assert_eq!(bounded_line_lossy(b"caf\xe9\n", 10), "caf\u{fffd} ");
        assert_eq!(bounded_line_lossy(&[b'a'; 1000], 5), "aaaaa");
    }
}
