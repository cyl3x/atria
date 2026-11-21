//! What a drop carries and what of it a window takes: which of the offered types are read, and
//! how the bytes of each become text or a list of local paths. Everything here is pure, since
//! every byte of it comes from another program: a source can offer any types, write any bytes and
//! name any path, and a list that is not entirely good is rejected whole rather than trimmed.

use std::{
    ffi::OsString,
    os::unix::ffi::OsStringExt as _,
    path::{Path, PathBuf},
};

use i_slint_core::{DataTransfer, SharedString};

use crate::clipboard::TEXT_TYPES;

/// The type of a list of files.
pub(super) const URI_LIST: &str = "text/uri-list";

/// The most text a drop reads, in bytes.
pub(super) const TEXT_LIMIT: usize = 1 << 20;

/// The most a list of files reads, in bytes.
pub(super) const URI_LIST_LIMIT: usize = 64 << 10;

/// The most entries a list of files has.
const MAX_ENTRIES: usize = 512;

/// The longest line of a list of files, in bytes.
const MAX_LINE: usize = 4096;

/// Which of the types an offer has are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Wants {
    /// The text type the offer has that is the most preferred, if it has one.
    pub(super) text: Option<&'static str>,
    /// Whether the offer has a list of files.
    pub(super) files: bool,
}

impl Wants {
    /// Whether the offer has nothing a window takes.
    pub(super) fn is_none(self) -> bool {
        self.text.is_none() && !self.files
    }
}

/// Picks the types to read from the ones the source offers, in one pass over the list. Other types
/// are ignored.
pub(super) fn classify(offered: &[String]) -> Wants {
    let mut text: Option<usize> = None;
    let mut files = false;
    for offer in offered {
        if offer == URI_LIST {
            files = true;
        } else if let Some(rank) = TEXT_TYPES.iter().position(|wanted| wanted == offer)
            && text.is_none_or(|best| rank < best)
        {
            text = Some(rank);
        }
    }
    Wants {
        text: text.and_then(|rank| TEXT_TYPES.get(rank).copied()),
        files,
    }
}

/// The text of a drop: valid UTF-8 and not empty, or nothing.
pub(super) fn decode_text(bytes: Vec<u8>) -> Option<String> {
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.is_empty())
}

/// The local paths of a `text/uri-list`: every entry `file:///absolute/path` or
/// `file://localhost/absolute/path`, percent-decoded, or nothing. A line of more than 4096 bytes,
/// more than 512 entries, an entry that is anything else (another scheme or host, a query or a
/// fragment, a relative path, a NUL, a `..` segment, a bad `%XX`) and a list with no entry reject
/// the whole list. Comments (`#`) and blank lines are skipped. No path is looked at on disk: a
/// mount that hangs would hang the shell with it.
pub(super) fn parse_uri_list(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    if bytes.len() > URI_LIST_LIMIT {
        return None;
    }
    let mut paths = Vec::new();
    for line in bytes.split(|byte| *byte == b'\n') {
        if line.len() > MAX_LINE {
            return None;
        }
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() || line.first() == Some(&b'#') {
            continue;
        }
        if paths.len() >= MAX_ENTRIES {
            return None;
        }
        paths.push(parse_entry(line)?);
    }
    (!paths.is_empty()).then_some(paths)
}

fn parse_entry(line: &[u8]) -> Option<PathBuf> {
    let line = std::str::from_utf8(line).ok()?;
    let rest = line.strip_prefix("file://")?;
    let path = rest
        .strip_prefix("localhost")
        .unwrap_or(rest)
        .strip_prefix('/')
        .map(str::as_bytes)?;
    if path.iter().any(|byte| matches!(byte, b'?' | b'#' | 0)) {
        return None;
    }
    let mut decoded = vec![b'/'];
    let mut bytes = path.iter().copied();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = hex(bytes.next()?)?;
            let low = hex(bytes.next()?)?;
            decoded.push(high << 4 | low);
        } else {
            decoded.push(byte);
        }
    }
    if decoded.contains(&0)
        || decoded
            .split(|byte| *byte == b'/')
            .any(|part| part == b"..")
    {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(decoded)))
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
}

/// What the reads of one enter gave.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Payload {
    pub(super) text: Option<String>,
    pub(super) files: Option<Vec<PathBuf>>,
}

impl Payload {
    /// The type to accept: the list of files when it parsed, otherwise the text type; `None` when
    /// there is nothing to take.
    pub(super) fn accepted(&self, wants: Wants) -> Option<&'static str> {
        if self.files.is_some() {
            Some(URI_LIST)
        } else if self.text.is_some() {
            wants.text
        } else {
            None
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.text.is_none() && self.files.is_none()
    }

    /// What a window's `DropArea` reads from `event.data`.
    pub(super) fn transfer(&self) -> DataTransfer {
        let mut data = DataTransfer::default();
        if let Some(text) = &self.text {
            data.set_plain_text(SharedString::from(text.as_str()));
        }
        if let Some(files) = &self.files {
            data.set_file_paths(files.iter().map(PathBuf::as_path).collect::<Vec<&Path>>());
        }
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn paths(list: &str) -> Option<Vec<String>> {
        parse_uri_list(list.as_bytes()).map(|paths| {
            paths
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect()
        })
    }

    #[test]
    fn the_best_text_type_and_the_list_of_files_are_picked_and_the_rest_ignored() {
        assert_eq!(
            classify(&types(&[
                "image/png",
                "text/plain",
                "UTF8_STRING",
                "text/uri-list"
            ])),
            Wants {
                text: Some("UTF8_STRING"),
                files: true
            }
        );
        assert_eq!(
            classify(&types(&["text/plain;charset=utf-8", "text/plain"])),
            Wants {
                text: Some("text/plain;charset=utf-8"),
                files: false
            }
        );
    }

    #[test]
    fn an_offer_with_nothing_wanted_has_nothing() {
        assert!(classify(&types(&["image/png", "application/x-foo"])).is_none());
        assert!(classify(&[]).is_none());
    }

    #[test]
    fn ten_thousand_types_are_one_pass_and_the_right_one_is_found() {
        let mut offered: Vec<String> = (0..10_000).map(|number| format!("x/{number}")).collect();
        offered.push("text/plain".to_owned());
        offered.insert(5_000, "text/uri-list".to_owned());
        assert_eq!(
            classify(&offered),
            Wants {
                text: Some("text/plain"),
                files: true
            }
        );
    }

    #[test]
    fn text_is_utf8_and_not_empty() {
        assert_eq!(
            decode_text("café".as_bytes().to_vec()),
            Some("café".to_owned())
        );
        assert_eq!(decode_text(vec![0xff, 0xfe]), None);
        assert_eq!(decode_text(Vec::new()), None);
    }

    #[test]
    fn good_entries_give_their_paths() {
        assert_eq!(
            paths("file:///home/me/a%20b.txt\r\nfile://localhost/tmp/caf%C3%A9\r\n"),
            Some(vec!["/home/me/a b.txt".to_owned(), "/tmp/café".to_owned()])
        );
        assert_eq!(paths("file:///x"), Some(vec!["/x".to_owned()]));
        assert_eq!(paths("file:///"), Some(vec!["/".to_owned()]));
    }

    #[test]
    fn comments_blank_lines_and_both_line_ends_are_skipped_or_split() {
        assert_eq!(
            paths("# copied\n\nfile:///a\n\r\nfile:///b\r\n"),
            Some(vec!["/a".to_owned(), "/b".to_owned()])
        );
    }

    #[test]
    fn an_encoded_separator_is_a_separator_and_dots_are_checked_after_decoding() {
        assert_eq!(paths("file:///a%2Fb"), Some(vec!["/a/b".to_owned()]));
        assert_eq!(paths("file:///a/%2e%2e/b"), None);
        assert_eq!(paths("file:///a%2F..%2Fb"), None);
        assert_eq!(paths("file:///a/../b"), None);
        // dots inside a name are a name
        assert_eq!(
            paths("file:///a/..b/c.."),
            Some(vec!["/a/..b/c..".to_owned()])
        );
    }

    #[test]
    fn one_bad_entry_rejects_the_whole_list() {
        for bad in [
            "http://example.org/a",
            "file://host/x",
            "file://localhostx/y",
            "file://relative",
            "file://",
            "/plain/path",
            "file:///a?query",
            "file:///a#fragment",
            "file:///a%zz",
            "file:///a%2",
            "file:///a%",
            "file:///a%00b",
            "file:///a\0b",
        ] {
            assert_eq!(paths(bad), None, "{bad}");
            assert_eq!(paths(&format!("file:///good\r\n{bad}\r\n")), None, "{bad}");
        }
    }

    #[test]
    fn a_line_that_is_not_utf8_rejects_the_whole_list() {
        assert_eq!(parse_uri_list(b"file:///a\nfile:///\xff\xfe\n"), None);
    }

    #[test]
    fn a_list_without_an_entry_is_nothing() {
        assert_eq!(paths(""), None);
        assert_eq!(paths("# only a comment\r\n\r\n"), None);
    }

    #[test]
    fn the_limits_are_entries_line_length_and_size() {
        let line = |number: usize| format!("file:///f{number}\r\n");
        let at_limit: String = (0..MAX_ENTRIES).map(line).collect();
        assert_eq!(paths(&at_limit).map(|list| list.len()), Some(MAX_ENTRIES));
        let over: String = (0..=MAX_ENTRIES).map(line).collect();
        assert_eq!(paths(&over), None);

        let long = format!("file:///{}", "a".repeat(MAX_LINE - "file:///".len()));
        assert_eq!(paths(&long).map(|list| list.len()), Some(1));
        assert_eq!(paths(&format!("{long}a")), None);

        let big = vec![b'\n'; URI_LIST_LIMIT + 1];
        assert_eq!(parse_uri_list(&big), None);
    }

    #[test]
    fn a_name_that_is_not_utf8_after_decoding_is_kept_as_bytes() {
        let paths = parse_uri_list(b"file:///a%FFb").unwrap();
        assert_eq!(
            paths
                .first()
                .map(|path| path.as_os_str().as_encoded_bytes()),
            Some(&b"/a\xffb"[..])
        );
    }

    #[test]
    fn the_accepted_type_is_the_files_when_they_parsed_else_the_text() {
        let wants = classify(&types(&["text/plain", "text/uri-list"]));
        let both = Payload {
            text: Some("a".to_owned()),
            files: Some(vec![PathBuf::from("/a")]),
        };
        let text = Payload {
            text: Some("a".to_owned()),
            files: None,
        };
        assert_eq!(both.accepted(wants), Some(URI_LIST));
        assert_eq!(text.accepted(wants), Some("text/plain"));
        assert_eq!(Payload::default().accepted(wants), None);
        assert!(Payload::default().is_empty());
    }

    #[test]
    fn a_payload_becomes_what_a_config_reads() {
        let payload = Payload {
            text: Some("hello".to_owned()),
            files: Some(vec![PathBuf::from("/a b")]),
        };
        let data = payload.transfer();
        assert_eq!(data.plain_text().unwrap().as_str(), "hello");
        assert_eq!(
            data.file_paths().unwrap().collect::<Vec<_>>(),
            [Path::new("/a b")]
        );
        assert!(Payload::default().transfer().is_empty());
    }

    /// Hostile and broken lists: whatever the bytes, the parser answers within the limits or
    /// rejects the whole list.
    mod fuzz {
        use std::path::Component;

        use proptest::{collection::vec, prelude::*, sample::select};

        use super::*;

        /// What a list that parsed has to be, whatever it was made of.
        fn check(bytes: &[u8], parsed: Option<&Vec<PathBuf>>) {
            if let Some(paths) = parsed {
                assert!(bytes.len() <= URI_LIST_LIMIT);
                assert!((1..=MAX_ENTRIES).contains(&paths.len()));
                for path in paths {
                    assert!(path.is_absolute(), "{path:?}");
                    assert!(
                        path.components()
                            .all(|part| !matches!(part, Component::ParentDir)),
                        "{path:?}"
                    );
                    assert!(!path.as_os_str().as_encoded_bytes().contains(&0));
                }
                // one entry for each line that is neither blank nor a comment
                let lines = bytes
                    .split(|byte| *byte == b'\n')
                    .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
                    .filter(|line| !line.is_empty() && line.first() != Some(&b'#'))
                    .count();
                assert_eq!(paths.len(), lines);
            }
            // all or nothing: a bad line anywhere spoils the list
            let spoilers: [&[u8]; 4] = [
                b"file:///x?q",
                b"file:///x#f",
                b"file:///a/../b",
                b"http://x/y",
            ];
            for bad in spoilers {
                let after = [bytes, b"\n", bad, b"\n"].concat();
                let before = [bad, b"\n", bytes].concat();
                assert_eq!(parse_uri_list(&after), None);
                assert_eq!(parse_uri_list(&before), None);
            }
        }

        /// Pieces a hostile list is made of.
        fn piece() -> impl Strategy<Value = Vec<u8>> {
            prop_oneof![
                select(vec![
                    "file://",
                    "file://localhost",
                    "/",
                    "//",
                    "/..",
                    "..",
                    "/.",
                    "%2e%2e",
                    "%2F",
                    "%",
                    "%zz",
                    "%0",
                    "%00",
                    "?",
                    "#",
                    "?a=b",
                    "#frag",
                    "\r\n",
                    "\n",
                    "\r",
                    "# comment",
                    " ",
                    "a",
                    "é",
                    "~",
                    "\t",
                ])
                .prop_map(|piece| piece.as_bytes().to_vec()),
                Just(vec![0xff, 0xfe]),
                Just(vec![0]),
                vec(any::<u8>(), 0..4),
            ]
        }

        proptest! {
            #[test]
            fn random_bytes_are_rejected_or_are_paths_within_the_limits(
                bytes in prop_oneof![vec(any::<u8>(), 0..300), vec(any::<u8>(), URI_LIST_LIMIT - 4..URI_LIST_LIMIT + 4)],
            ) {
                check(&bytes, parse_uri_list(&bytes).as_ref());
            }

            #[test]
            fn broken_lines_are_rejected_or_are_paths_within_the_limits(
                pieces in vec(piece(), 0..40),
            ) {
                let bytes = pieces.concat();
                check(&bytes, parse_uri_list(&bytes).as_ref());
            }

            #[test]
            fn a_list_of_good_lines_is_taken_up_to_its_limits_and_whole(
                names in vec(vec(select(b"abc XYZ09.-_~%\n\r\t\xc3\xa9\xff".to_vec()), 1..40), 0..520),
                ends in select(vec!["\n", "\r\n"]),
                comments in any::<bool>(),
            ) {
                // every name is a segment of its own, written with every byte escaped; `..` is no name
                let mut text = Vec::new();
                let mut expected = Vec::new();
                for name in names.iter().filter(|name| name.as_slice() != b"..") {
                    if comments {
                        text.extend_from_slice(b"# note\r\n\r\n");
                    }
                    text.extend_from_slice(b"file:///");
                    for byte in name {
                        text.extend_from_slice(format!("%{byte:02X}").as_bytes());
                    }
                    text.extend_from_slice(ends.as_bytes());
                    let mut path = vec![b'/'];
                    path.extend_from_slice(name);
                    expected.push(PathBuf::from(OsString::from_vec(path)));
                }
                let parsed = parse_uri_list(&text);
                let fits = (1..=MAX_ENTRIES).contains(&expected.len()) && text.len() <= URI_LIST_LIMIT;
                prop_assert_eq!(parsed.as_ref(), fits.then_some(&expected));
                check(&text, parsed.as_ref());
            }

            #[test]
            fn a_line_is_taken_up_to_its_length_limit(extra in 0usize..12, filler in 0usize..8) {
                let length = MAX_LINE - 6 + extra;
                let line = format!("file:///{}", "a".repeat(length - "file:///".len()));
                let text = format!("{}{line}", "\n".repeat(filler));
                let parsed = parse_uri_list(text.as_bytes());
                prop_assert_eq!(parsed.is_some(), line.len() <= MAX_LINE);
                check(text.as_bytes(), parsed.as_ref());
            }

            #[test]
            fn text_is_taken_whole_when_it_is_utf8_and_not_empty(bytes in vec(any::<u8>(), 0..64)) {
                let expected = std::str::from_utf8(&bytes).ok().filter(|text| !text.is_empty());
                let decoded = decode_text(bytes.clone());
                prop_assert_eq!(decoded.as_deref(), expected);
            }
        }
    }
}
