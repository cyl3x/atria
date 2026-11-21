//! What a drag out of a window offers: the text and the local paths of the `DragArea`'s data, as
//! the types other programs ask for. The bytes are made once, when the drag starts, and written to
//! each target's pipe as it asks (`transfer.rs`). Images are not offered.

use std::{os::unix::ffi::OsStrExt as _, path::Path, rc::Rc};

use i_slint_core::DataTransfer;

use super::drop_payload::URI_LIST;
use crate::clipboard::TEXT_TYPES;

/// What a drag offers, by type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Offer {
    text: Option<Rc<str>>,
    files: Option<Rc<str>>,
}

impl Offer {
    /// The offer of `data`; `None` when it has no text and no path to give, which leaves the drag
    /// to the window.
    pub(crate) fn of(data: &DataTransfer) -> Option<Self> {
        let text = data
            .plain_text()
            .ok()
            .filter(|text| !text.is_empty())
            .map(|text| Rc::from(text.as_str()));
        let files = data
            .file_paths()
            .ok()
            .and_then(uri_list)
            .map(Rc::<str>::from);
        (text.is_some() || files.is_some()).then_some(Self { text, files })
    }

    /// The types to offer, the list of files first.
    pub(crate) fn types(&self) -> Vec<&'static str> {
        let files = self.files.is_some().then_some(URI_LIST);
        let text = self
            .text
            .is_some()
            .then_some(TEXT_TYPES)
            .into_iter()
            .flatten();
        files.into_iter().chain(text).collect()
    }

    /// What `mime` is asked for, or nothing for a type the offer doesn't have.
    pub(crate) fn payload(&self, mime: &str) -> Option<Rc<str>> {
        let bytes = if mime == URI_LIST {
            &self.files
        } else if TEXT_TYPES.contains(&mime) {
            &self.text
        } else {
            return None;
        };
        bytes.clone()
    }
}

/// The `text/uri-list` of `paths`: a `file://` line each, percent-encoded, ended by CRLF. `None`
/// for no path, and when any is not absolute, since a relative one means nothing to another
/// program.
pub(crate) fn uri_list<'a>(paths: impl Iterator<Item = &'a Path>) -> Option<String> {
    let mut list = String::new();
    for path in paths {
        if !path.is_absolute() {
            return None;
        }
        list.push_str("file://");
        for &byte in path.as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
                list.push(char::from(byte));
            } else {
                list.push('%');
                list.push(hex(byte >> 4));
                list.push(hex(byte & 0xf));
            }
        }
        list.push_str("\r\n");
    }
    (!list.is_empty()).then_some(list)
}

/// The upper-case hex digit of the low four bits of `nibble`.
fn hex(nibble: u8) -> char {
    char::from_digit(u32::from(nibble & 0xf), 16).map_or('0', |digit| digit.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use i_slint_core::SharedString;

    use super::{super::drop_payload::parse_uri_list, *};

    fn list(paths: &[&str]) -> Option<String> {
        uri_list(paths.iter().map(Path::new))
    }

    #[test]
    fn a_path_is_a_file_url_with_the_odd_bytes_encoded_and_a_crlf() {
        assert_eq!(
            list(&["/home/a b/é.txt", "/tmp/50%#?"]).as_deref(),
            Some("file:///home/a%20b/%C3%A9.txt\r\nfile:///tmp/50%25%23%3F\r\n")
        );
    }

    #[test]
    fn a_relative_path_or_no_path_is_no_list() {
        assert_eq!(list(&["/a", "b/c"]), None);
        assert_eq!(list(&[]), None);
    }

    #[test]
    fn what_is_written_is_read_back_whole() {
        let names = ["/a/b", "/x y/z%20", "/é/ü ö", "/l\nf", "/tab\t/#frag?q"];
        let written = list(&names).unwrap_or_default();
        let read = parse_uri_list(written.as_bytes()).unwrap_or_default();
        assert_eq!(
            read,
            names.iter().map(PathBuf::from).collect::<Vec<PathBuf>>()
        );
    }

    fn data(text: &str, paths: &[&str]) -> DataTransfer {
        let mut data = DataTransfer::default();
        data.set_plain_text(SharedString::from(text));
        if !paths.is_empty() {
            data.set_file_paths(paths.iter().map(Path::new).collect::<Vec<&Path>>());
        }
        data
    }

    #[test]
    fn text_is_offered_in_every_text_type() {
        let offer = Offer::of(&data("hello", &[])).unwrap();
        assert_eq!(offer.types(), TEXT_TYPES.to_vec());
        for mime in TEXT_TYPES {
            assert_eq!(offer.payload(mime).as_deref(), Some("hello"));
        }
        assert_eq!(offer.payload(URI_LIST), None);
        assert_eq!(offer.payload("image/png"), None);
    }

    #[test]
    fn paths_are_offered_as_a_list_and_with_text_after_it() {
        let offer = Offer::of(&data("", &["/a"])).unwrap();
        assert_eq!(offer.types(), vec![URI_LIST]);
        assert_eq!(offer.payload(URI_LIST).as_deref(), Some("file:///a\r\n"));
        assert_eq!(offer.payload("text/plain"), None);
        let both = Offer::of(&data("a", &["/a"])).unwrap();
        assert_eq!(both.types().first(), Some(&URI_LIST));
        assert_eq!(both.types().len(), 1 + TEXT_TYPES.len());
    }

    #[test]
    fn data_without_text_or_an_absolute_path_has_no_offer() {
        assert_eq!(Offer::of(&DataTransfer::default()), None);
        assert_eq!(Offer::of(&data("", &["relative"])), None);
        // a relative path spoils its list and leaves the text
        let offer = Offer::of(&data("t", &["/a", "b"])).unwrap();
        assert_eq!(offer.types(), TEXT_TYPES.to_vec());
    }

    /// Any path a window offers is written so another program reads back what was written, or is
    /// refused.
    mod fuzz {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt as _;

        use proptest::{collection::vec, prelude::*};

        use super::*;

        fn absolute(segments: &[Vec<u8>]) -> PathBuf {
            let mut path = Vec::new();
            for segment in segments {
                path.push(b'/');
                path.extend_from_slice(segment);
            }
            PathBuf::from(OsString::from_vec(path))
        }

        /// A name of a few bytes with no `/` and no NUL, and not `..`.
        fn segment() -> impl Strategy<Value = Vec<u8>> {
            vec(any::<u8>(), 1..24).prop_map(|mut name| {
                for byte in &mut name {
                    if matches!(*byte, 0 | b'/') {
                        *byte = b'_';
                    }
                }
                if name == b".." {
                    name.push(b'.');
                }
                name
            })
        }

        proptest! {
            #[test]
            fn the_list_written_is_read_back_unchanged(
                paths in vec(vec(segment(), 1..4).prop_map(|segments| absolute(&segments)), 1..16),
            ) {
                let written = uri_list(paths.iter().map(PathBuf::as_path));
                let written = written.expect("absolute paths have a list");
                prop_assert!(written.is_ascii());
                prop_assert!(written.ends_with("\r\n"));
                prop_assert_eq!(parse_uri_list(written.as_bytes()), Some(paths));
            }

            #[test]
            fn whatever_is_written_is_read_back_unchanged_or_not_at_all(
                names in vec(vec(any::<u8>(), 0..40), 0..24),
            ) {
                // any bytes at all as paths: with a `..`, a NUL or an empty name too
                let paths: Vec<PathBuf> = names
                    .into_iter()
                    .map(|name| PathBuf::from(OsString::from_vec(name)))
                    .collect();
                let written = uri_list(paths.iter().map(PathBuf::as_path));
                prop_assert_eq!(
                    written.is_some(),
                    !paths.is_empty() && paths.iter().all(|path| path.is_absolute())
                );
                if let Some(written) = written {
                    prop_assert!(written.is_ascii());
                    if let Some(read) = parse_uri_list(written.as_bytes()) {
                        prop_assert_eq!(read, paths);
                    }
                }
            }

            #[test]
            fn one_relative_path_refuses_the_list(
                mut paths in vec(vec(segment(), 1..4).prop_map(|segments| absolute(&segments)), 0..8),
                at in any::<prop::sample::Index>(),
                relative in vec(segment(), 1..3),
            ) {
                // a relative path made of names has no leading slash
                let mut name = Vec::new();
                for (index, segment) in relative.iter().enumerate() {
                    if index > 0 {
                        name.push(b'/');
                    }
                    name.extend_from_slice(segment);
                }
                let relative = PathBuf::from(OsString::from_vec(name));
                let place = at.index(paths.len() + 1);
                paths.insert(place, relative);
                prop_assert_eq!(uri_list(paths.iter().map(PathBuf::as_path)), None);
            }
        }
    }
}
