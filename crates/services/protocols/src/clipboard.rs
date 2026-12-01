//! What a selection is, from its formats, and the history of what was copied. Plain data, tested
//! without a compositor.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::state::{ClipboardEntry, ClipboardKind, EntryId, Text};

/// The quota of unpinned text a history keeps until a config sets another.
pub(crate) const DEFAULT_QUOTA: u64 = 1 << 20;
/// Text larger than this isn't read: it stays a selection without text.
pub(crate) const MAX_TEXT: usize = 4 << 20;
/// An image is counted, not kept: decoding it would cost a decoder for a preview a config can't
/// ask for without the bytes. Counting stops here and the size stays unknown.
pub(crate) const MAX_IMAGE: u64 = 64 << 20;
/// Entries without text cost no quota, so their count is bounded instead.
const MAX_METADATA_ENTRIES: usize = 100;
/// The unpinned text entries a history keeps, whatever the quota: a quota of bytes alone allows
/// hundreds of thousands of tiny texts, and every change republishes and diffs the whole list.
pub(crate) const MAX_TEXT_ENTRIES: usize = 500;
/// The MIME types of one offer that are kept; the rest of a longer list is dropped.
pub(crate) const MAX_MIME_TYPES: usize = 64;
/// The longest MIME type kept, in bytes.
pub(crate) const MAX_MIME_BYTES: usize = 256;

/// The hint password managers put on a selection they don't want kept.
const SECRET_HINT: &str = "x-kde-passwordManagerHint";

/// Text formats in the order they are asked for: UTF-8 first.
const TEXT_FORMATS: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];

/// The MIME types of an offer as they arrive, bounded: at most [`MAX_MIME_TYPES`] of at most
/// [`MAX_MIME_BYTES`] each, except that a password manager's hint is always kept, however late it
/// comes, so [`Handling::of`] still sees it.
#[derive(Debug, Default)]
pub(crate) struct OfferedTypes(Vec<String>);

impl OfferedTypes {
    pub(crate) fn push(&mut self, mime: String) {
        if mime == SECRET_HINT {
            if !self.0.contains(&mime) {
                if self.0.len() >= MAX_MIME_TYPES {
                    self.0.pop();
                }
                self.0.push(mime);
            }
        } else if self.0.len() < MAX_MIME_TYPES && mime.len() <= MAX_MIME_BYTES {
            self.0.push(mime);
        }
    }

    pub(crate) fn into_vec(self) -> Vec<String> {
        self.0
    }
}

/// What to do with a selection offering these formats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Handling {
    /// A password manager's: leave it alone.
    Secret,
    /// Read this text format.
    Text(String),
    /// Count this image format.
    Image(String),
    /// Nothing to read.
    Other,
}

impl Handling {
    pub(crate) fn of(mime_types: &[String]) -> Self {
        if mime_types.iter().any(|mime| mime == SECRET_HINT) {
            return Self::Secret;
        }
        for format in TEXT_FORMATS {
            if let Some(mime) = mime_types
                .iter()
                .find(|mime| mime.eq_ignore_ascii_case(format))
            {
                return Self::Text(mime.clone());
            }
        }
        let image = mime_types
            .iter()
            .find(|mime| mime.as_str() == "image/png")
            .or_else(|| mime_types.iter().find(|mime| mime.starts_with("image/")));
        image.map_or(Self::Other, |mime| Self::Image(mime.clone()))
    }

    pub(crate) fn kind(&self) -> ClipboardKind {
        match self {
            Self::Secret => ClipboardKind::Secret,
            Self::Text(_) => ClipboardKind::Text,
            Self::Image(_) => ClipboardKind::Image,
            Self::Other => ClipboardKind::Other,
        }
    }
}

/// The formats a selection of ours offers.
pub(crate) const OFFERED_TEXT_FORMATS: [&str; 4] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
];

/// The id of the next entry, for the process: a history that is dropped and made again never
/// gives an id its predecessor gave, so an action for an entry that is gone can't reach another.
static NEXT_ENTRY: AtomicU64 = AtomicU64::new(1);

/// The history: newest copy first, unpinned text within a quota.
#[derive(Debug)]
pub(crate) struct History {
    entries: Vec<ClipboardEntry>,
    quota: u64,
}

impl Default for History {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            quota: DEFAULT_QUOTA,
        }
    }
}

impl History {
    pub(crate) fn entries(&self) -> &[ClipboardEntry] {
        &self.entries
    }

    pub(crate) fn quota(&self) -> u64 {
        self.quota
    }

    pub(crate) fn set_quota(&mut self, quota: u64) {
        self.quota = quota;
        self.evict();
    }

    /// Records a copy. Text already in the history moves to the front and keeps its pin;
    /// text larger than the quota isn't kept.
    pub(crate) fn add(&mut self, mut entry: ClipboardEntry) {
        if entry.kind == ClipboardKind::Text {
            if let Some(at) = self
                .entries
                .iter()
                .position(|known| known.kind == ClipboardKind::Text && known.text == entry.text)
            {
                let mut known = self.entries.remove(at);
                known.time = entry.time;
                self.entries.insert(0, known);
                return;
            }
            if entry.size > self.quota {
                return;
            }
        }
        entry.id = EntryId(NEXT_ENTRY.fetch_add(1, Ordering::Relaxed));
        self.entries.insert(0, entry);
        self.evict();
    }

    pub(crate) fn pin(&mut self, id: EntryId, pinned: bool) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
            entry.pinned = pinned;
            self.evict();
        }
    }

    pub(crate) fn remove(&mut self, id: EntryId) {
        self.entries.retain(|entry| entry.id != id);
    }

    /// Drops everything unpinned.
    pub(crate) fn clear(&mut self) {
        self.entries.retain(|entry| entry.pinned);
    }

    pub(crate) fn drop_all(&mut self) {
        self.entries.clear();
    }

    pub(crate) fn text_of(&self, id: EntryId) -> Option<&Text> {
        self.entries
            .iter()
            .find(|entry| entry.id == id && entry.kind == ClipboardKind::Text)
            .map(|entry| &entry.text)
    }

    /// Drops the oldest unpinned entries until the text fits the quota and the rest is few.
    fn evict(&mut self) {
        let mut text: u64 = 0;
        let mut texts = 0;
        let mut metadata = 0;
        let mut keep = Vec::with_capacity(self.entries.len());
        for entry in self.entries.drain(..) {
            if entry.pinned {
                keep.push(entry);
                continue;
            }
            if entry.kind == ClipboardKind::Text {
                text = text.saturating_add(entry.size);
                texts += 1;
                if text > self.quota || texts > MAX_TEXT_ENTRIES {
                    continue;
                }
            } else {
                metadata += 1;
                if metadata > MAX_METADATA_ENTRIES {
                    continue;
                }
            }
            keep.push(entry);
        }
        self.entries = keep;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mimes(list: &[&str]) -> Vec<String> {
        list.iter().map(|mime| (*mime).to_owned()).collect()
    }

    fn text(value: &str) -> ClipboardEntry {
        ClipboardEntry {
            id: EntryId(0),
            pinned: false,
            time: 1,
            kind: ClipboardKind::Text,
            mime_types: mimes(&["text/plain"]).into(),
            text: Text(value.into()),
            size: value.len() as u64,
        }
    }

    #[test]
    fn utf8_text_is_asked_for_first() {
        assert_eq!(
            Handling::of(&mimes(&["STRING", "text/plain;charset=utf-8", "text/html"])),
            Handling::Text("text/plain;charset=utf-8".into())
        );
        assert_eq!(
            Handling::of(&mimes(&["text/html", "text/plain"])),
            Handling::Text("text/plain".into())
        );
    }

    #[test]
    fn images_files_and_secrets_are_told_apart() {
        assert_eq!(
            Handling::of(&mimes(&["image/jpeg", "image/png"])),
            Handling::Image("image/png".into())
        );
        assert_eq!(Handling::of(&mimes(&["text/uri-list"])), Handling::Other);
        assert_eq!(Handling::of(&[]), Handling::Other);
        assert_eq!(
            Handling::of(&mimes(&["text/plain", "x-kde-passwordManagerHint"])),
            Handling::Secret
        );
    }

    #[test]
    fn an_offer_keeps_a_bounded_list_and_a_late_password_hint() {
        let mut offered = OfferedTypes::default();
        for index in 0..10_000 {
            offered.push(format!("application/x-{index}"));
        }
        offered.push("x".repeat(MAX_MIME_BYTES + 1));
        offered.push(SECRET_HINT.to_owned());
        offered.push(SECRET_HINT.to_owned());
        let types = offered.into_vec();
        assert_eq!(types.len(), MAX_MIME_TYPES);
        assert_eq!(types.iter().filter(|mime| *mime == SECRET_HINT).count(), 1);
        assert_eq!(Handling::of(&types), Handling::Secret);

        let mut long = OfferedTypes::default();
        long.push("y".repeat(MAX_MIME_BYTES + 1));
        long.push("text/plain".into());
        assert_eq!(long.into_vec(), ["text/plain"]);
    }

    #[test]
    fn text_entries_are_bounded_by_count_as_well_as_by_quota() {
        let mut history = History::default();
        for index in 0..(MAX_TEXT_ENTRIES + 50) {
            history.add(text(&format!("{index:03}")));
        }
        assert_eq!(history.entries().len(), MAX_TEXT_ENTRIES);
        assert_eq!(&*history.entries()[0].text.0, "549");
    }

    fn id_of(history: &History, value: &str) -> EntryId {
        history
            .entries()
            .iter()
            .find(|entry| &*entry.text.0 == value)
            .map(|entry| entry.id)
            .expect("an entry with the text")
    }

    #[test]
    fn an_entry_id_is_never_given_again_to_a_history_made_later() {
        let mut first = History::default();
        first.add(text("a"));
        let mut second = History::default();
        second.add(text("a"));

        assert_ne!(first.entries()[0].id, second.entries()[0].id);
    }

    #[test]
    fn a_copy_that_is_already_there_moves_to_the_front_and_keeps_its_pin() {
        let mut history = History::default();
        history.add(text("a"));
        history.add(text("b"));
        let a = id_of(&history, "a");
        history.pin(a, true);

        history.add(text("a"));

        let texts: Vec<_> = history.entries().iter().map(|e| &*e.text.0).collect();
        assert_eq!(texts, ["a", "b"]);
        assert!(history.entries()[0].pinned);
        assert_eq!(history.entries()[0].id, a);
    }

    #[test]
    fn the_quota_evicts_the_oldest_unpinned_text() {
        let mut history = History::default();
        history.set_quota(10);
        history.add(text("aaaa"));
        let aaaa = id_of(&history, "aaaa");
        history.pin(aaaa, true);
        history.add(text("bbbb"));
        history.add(text("cccc"));
        history.add(text("dddd"));

        let texts: Vec<_> = history.entries().iter().map(|e| &*e.text.0).collect();
        assert_eq!(texts, ["dddd", "cccc", "aaaa"]);
    }

    #[test]
    fn text_larger_than_the_quota_is_not_kept() {
        let mut history = History::default();
        history.set_quota(3);

        history.add(text("four"));

        assert_eq!(history.entries(), []);
    }

    #[test]
    fn clearing_keeps_what_is_pinned() {
        let mut history = History::default();
        history.add(text("a"));
        history.add(text("b"));
        let a = id_of(&history, "a");
        history.pin(a, true);

        history.clear();

        assert_eq!(history.entries().len(), 1);
        assert_eq!(&*history.entries()[0].text.0, "a");
    }

    #[test]
    fn entries_without_text_are_bounded_by_count() {
        let mut history = History::default();
        for _ in 0..(MAX_METADATA_ENTRIES + 5) {
            history.add(ClipboardEntry {
                kind: ClipboardKind::Image,
                text: Text::default(),
                size: 1 << 20,
                ..text("")
            });
        }

        assert_eq!(history.entries().len(), MAX_METADATA_ENTRIES);
    }

    #[test]
    fn a_text_is_not_printed() {
        assert_eq!(format!("{:?}", Text("secret".into())), "Text(<6 bytes>)");
    }
}
