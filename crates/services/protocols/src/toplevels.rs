//! The windows the two protocols announce, joined into one list.
//!
//! `ext-foreign-toplevel-list-v1` gives each window a stable identifier but no state;
//! `zwlr-foreign-toplevel-management-v1` gives state and commands but no identifier, so a window
//! announced by both is matched by its application id and title, in announcement order. The book
//! is plain data keyed by the protocol objects' ids, so it is tested without a compositor.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use atria_core::{MAX_NAME_CHARS, bounded_line};

use crate::state::{Toplevel, ToplevelId};

/// The names of the outputs by the registry's name for them.
pub(crate) type OutputNames = HashMap<u32, String>;

/// A window's state as `zwlr-foreign-toplevel-management-v1` sends it.
#[expect(
    clippy::struct_excessive_bools,
    reason = "the protocol's four state flags, one field each"
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Flags {
    pub(crate) maximized: bool,
    pub(crate) minimized: bool,
    pub(crate) activated: bool,
    pub(crate) fullscreen: bool,
}

#[derive(Debug)]
struct ExtSide<K> {
    key: K,
    identifier: String,
    app_id: String,
    title: String,
    done: bool,
}

#[derive(Debug)]
struct WlrSide<K> {
    key: K,
    app_id: String,
    title: String,
    outputs: Vec<u32>,
    flags: Flags,
    /// Whether the window was activated at its last `done`, to tell a new activation from a repeat.
    was_activated: bool,
    done: bool,
}

/// One window, as known to one or both protocols.
#[derive(Debug)]
struct Entry<K> {
    seq: u64,
    ext: Option<ExtSide<K>>,
    wlr: Option<WlrSide<K>>,
    /// When the window was last activated, counted by [`Book::tick`]; 0 for never.
    activated_at: u64,
}

/// Which protocols the compositor has, which decides what a complete entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Bound {
    pub(crate) ext: bool,
    pub(crate) wlr: bool,
}

/// The sequence number of the next window, for the process: the made-up identifier of a window
/// the list doesn't name (`wlr-N`) is never given to another window after the windows are bound
/// again.
static NEXT_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub(crate) struct Book<K> {
    entries: Vec<Entry<K>>,
    tick: u64,
}

impl<K> Default for Book<K> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            tick: 0,
        }
    }
}

impl<K: Clone + PartialEq> Book<K> {
    fn push(&mut self, ext: Option<ExtSide<K>>, wlr: Option<WlrSide<K>>) {
        self.entries.push(Entry {
            seq: NEXT_SEQ.fetch_add(1, Ordering::Relaxed),
            ext,
            wlr,
            activated_at: 0,
        });
    }

    fn ext_mut(&mut self, key: &K) -> Option<&mut ExtSide<K>> {
        self.entries
            .iter_mut()
            .filter_map(|entry| entry.ext.as_mut())
            .find(|side| side.key == *key)
    }

    fn wlr_mut(&mut self, key: &K) -> Option<&mut WlrSide<K>> {
        self.entries
            .iter_mut()
            .filter_map(|entry| entry.wlr.as_mut())
            .find(|side| side.key == *key)
    }

    pub(crate) fn ext_added(&mut self, key: K) {
        self.push(
            Some(ExtSide {
                key,
                identifier: String::new(),
                app_id: String::new(),
                title: String::new(),
                done: false,
            }),
            None,
        );
    }

    pub(crate) fn ext_identifier(&mut self, key: &K, identifier: String) {
        if let Some(side) = self.ext_mut(key) {
            side.identifier = identifier;
        }
    }

    pub(crate) fn ext_app_id(&mut self, key: &K, app_id: String) {
        if let Some(side) = self.ext_mut(key) {
            side.app_id = bounded_line(app_id, MAX_NAME_CHARS);
        }
    }

    pub(crate) fn ext_title(&mut self, key: &K, title: String) {
        if let Some(side) = self.ext_mut(key) {
            side.title = bounded_line(title, MAX_NAME_CHARS);
        }
    }

    pub(crate) fn ext_done(&mut self, key: &K) {
        if let Some(side) = self.ext_mut(key) {
            side.done = true;
        }
        self.join();
    }

    /// Forgets the window's identifier side; the window goes once neither protocol has it.
    pub(crate) fn ext_closed(&mut self, key: &K) {
        for entry in &mut self.entries {
            if entry.ext.as_ref().is_some_and(|side| side.key == *key) {
                entry.ext = None;
            }
        }
        self.entries
            .retain(|entry| entry.ext.is_some() || entry.wlr.is_some());
    }

    pub(crate) fn wlr_added(&mut self, key: K) {
        self.push(
            None,
            Some(WlrSide {
                key,
                app_id: String::new(),
                title: String::new(),
                outputs: Vec::new(),
                flags: Flags::default(),
                was_activated: false,
                done: false,
            }),
        );
    }

    pub(crate) fn wlr_app_id(&mut self, key: &K, app_id: String) {
        if let Some(side) = self.wlr_mut(key) {
            side.app_id = bounded_line(app_id, MAX_NAME_CHARS);
        }
    }

    pub(crate) fn wlr_title(&mut self, key: &K, title: String) {
        if let Some(side) = self.wlr_mut(key) {
            side.title = bounded_line(title, MAX_NAME_CHARS);
        }
    }

    pub(crate) fn wlr_output_enter(&mut self, key: &K, output: u32) {
        if let Some(side) = self.wlr_mut(key)
            && !side.outputs.contains(&output)
        {
            side.outputs.push(output);
        }
    }

    pub(crate) fn wlr_output_leave(&mut self, key: &K, output: u32) {
        if let Some(side) = self.wlr_mut(key) {
            side.outputs.retain(|entered| *entered != output);
        }
    }

    pub(crate) fn wlr_state(&mut self, key: &K, flags: Flags) {
        if let Some(side) = self.wlr_mut(key) {
            side.flags = flags;
        }
    }

    /// The window `key`'s update is complete: a window activated since the last one moves to the
    /// front.
    pub(crate) fn wlr_done(&mut self, key: &K) {
        let newly_activated = self.wlr_mut(key).is_some_and(|side| {
            side.done = true;
            let newly = side.flags.activated && !side.was_activated;
            side.was_activated = side.flags.activated;
            newly
        });
        if newly_activated {
            self.tick = self.tick.saturating_add(1);
            let tick = self.tick;
            if let Some(entry) = self
                .entries
                .iter_mut()
                .find(|entry| entry.wlr.as_ref().is_some_and(|side| side.key == *key))
            {
                entry.activated_at = tick;
            }
        }
        self.join();
    }

    pub(crate) fn wlr_closed(&mut self, key: &K) {
        for entry in &mut self.entries {
            if entry.wlr.as_ref().is_some_and(|side| side.key == *key) {
                entry.wlr = None;
            }
        }
        self.entries
            .retain(|entry| entry.ext.is_some() || entry.wlr.is_some());
    }

    /// Matches each complete window only the controlling protocol knows with the first complete
    /// window only the list knows that has the same application id and title.
    fn join(&mut self) {
        let mut index = 0;
        while let Some(entry) = self.entries.get(index) {
            let candidate = entry
                .wlr
                .as_ref()
                .filter(|side| entry.ext.is_none() && side.done);
            let Some(side) = candidate else {
                index += 1;
                continue;
            };
            let partner = self.entries.iter().position(|other| {
                other.wlr.is_none()
                    && other.ext.as_ref().is_some_and(|ext| {
                        ext.done && ext.app_id == side.app_id && ext.title == side.title
                    })
            });
            let Some(partner) = partner else {
                index += 1;
                continue;
            };
            let merged = self.entries.remove(index);
            // removing an entry before the partner shifts it down by one
            let partner = if partner > index {
                partner - 1
            } else {
                partner
            };
            if let Some(target) = self.entries.get_mut(partner) {
                target.wlr = merged.wlr;
                target.activated_at = target.activated_at.max(merged.activated_at);
            }
        }
    }

    /// The window `id`'s key for `zwlr-foreign-toplevel-management-v1`, when it has one.
    pub(crate) fn wlr_key(&self, id: &ToplevelId, bound: Bound) -> Option<K> {
        self.entries
            .iter()
            .find(|entry| id_of(entry, bound).as_deref() == Some(id.0.as_str()))
            .and_then(|entry| entry.wlr.as_ref())
            .map(|side| side.key.clone())
    }

    /// The key of the window `id`'s `ext-foreign-toplevel-list-v1` handle: the one a capture
    /// source is made from. `None` where the list doesn't exist, or for a window it doesn't have.
    pub(crate) fn ext_key(&self, id: &ToplevelId, bound: Bound) -> Option<K> {
        if !bound.ext {
            return None;
        }
        self.entries
            .iter()
            .filter_map(|entry| entry.ext.as_ref())
            .find(|side| side.done && side.identifier == id.0)
            .map(|side| side.key.clone())
    }

    /// The complete windows, most recently activated first.
    pub(crate) fn snapshot(&self, bound: Bound, outputs: &OutputNames) -> Vec<Toplevel> {
        let mut shown: Vec<&Entry<K>> = self
            .entries
            .iter()
            .filter(|entry| {
                if bound.ext {
                    entry.ext.as_ref().is_some_and(|side| side.done)
                } else {
                    entry.wlr.as_ref().is_some_and(|side| side.done)
                }
            })
            .collect();
        shown.sort_by_key(|entry| (Reverse(entry.activated_at), entry.seq));
        shown
            .into_iter()
            .filter_map(|entry| {
                let id = id_of(entry, bound)?;
                let (app_id, title) = match (&entry.ext, &entry.wlr) {
                    (Some(ext), _) => (ext.app_id.clone(), ext.title.clone()),
                    (None, Some(wlr)) => (wlr.app_id.clone(), wlr.title.clone()),
                    (None, None) => return None,
                };
                let flags = entry
                    .wlr
                    .as_ref()
                    .map(|side| side.flags)
                    .unwrap_or_default();
                Some(Toplevel {
                    id: ToplevelId(id),
                    app_id,
                    title,
                    output: entry
                        .wlr
                        .as_ref()
                        .and_then(|side| side.outputs.first())
                        .and_then(|output| outputs.get(output))
                        .cloned(),
                    activated: flags.activated,
                    fullscreen: flags.fullscreen,
                    maximized: flags.maximized,
                    minimized: flags.minimized,
                    controllable: entry.wlr.is_some(),
                })
            })
            .collect()
    }
}

fn id_of<K>(entry: &Entry<K>, bound: Bound) -> Option<String> {
    if bound.ext {
        entry.ext.as_ref().map(|side| side.identifier.clone())
    } else {
        Some(format!("wlr-{}", entry.seq))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: Bound = Bound {
        ext: true,
        wlr: true,
    };

    fn ext(book: &mut Book<u32>, key: u32, identifier: &str, app_id: &str, title: &str) {
        book.ext_added(key);
        book.ext_identifier(&key, identifier.into());
        book.ext_app_id(&key, app_id.into());
        book.ext_title(&key, title.into());
        book.ext_done(&key);
    }

    fn wlr(book: &mut Book<u32>, key: u32, app_id: &str, title: &str, flags: Flags) {
        book.wlr_added(key);
        book.wlr_app_id(&key, app_id.into());
        book.wlr_title(&key, title.into());
        book.wlr_state(&key, flags);
        book.wlr_done(&key);
    }

    fn ids(book: &Book<u32>, bound: Bound) -> Vec<String> {
        book.snapshot(bound, &OutputNames::new())
            .into_iter()
            .map(|toplevel| toplevel.id.0)
            .collect()
    }

    #[test]
    fn a_title_and_an_app_id_are_bounded_before_a_chooser_shows_them() {
        let mut book = Book::default();
        let title = format!("{}\u{202e}gpj.exe\nnext line", "a".repeat(300));
        ext(&mut book, 1, "id-a", "app\u{202e}", &title);
        wlr(&mut book, 101, "app\u{202e}", &title, Flags::default());
        let windows = book.snapshot(BOTH, &OutputNames::new());
        let [window] = windows.as_slice() else {
            panic!("the two sides are one window: {windows:?}");
        };
        assert_eq!(window.app_id, "app");
        assert_eq!(window.title.chars().count(), MAX_NAME_CHARS);
        assert!(!window.title.contains('\u{202e}') && !window.title.contains('\n'));
        assert!(window.controllable, "both sides still match after bounding");
    }

    #[test]
    fn a_made_up_identifier_is_not_reused_by_a_book_made_later() {
        let mut first = Book::default();
        wlr(&mut first, 1, "app", "one", Flags::default());
        let mut second = Book::default();
        wlr(&mut second, 1, "app", "one", Flags::default());
        let only_wlr = Bound {
            ext: false,
            wlr: true,
        };

        let first = first.snapshot(only_wlr, &OutputNames::new());
        let second = second.snapshot(only_wlr, &OutputNames::new());

        assert_ne!(first[0].id, second[0].id);
    }

    #[test]
    fn a_window_both_protocols_announce_is_one_with_the_lists_identifier_and_the_states() {
        let mut book = Book::default();
        ext(&mut book, 1, "id-a", "app", "title");
        wlr(
            &mut book,
            101,
            "app",
            "title",
            Flags {
                maximized: true,
                ..Flags::default()
            },
        );

        let windows = book.snapshot(BOTH, &OutputNames::new());

        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].id, ToplevelId("id-a".into()));
        assert!(windows[0].maximized && windows[0].controllable);
        assert_eq!(book.wlr_key(&ToplevelId("id-a".into()), BOTH), Some(101));
    }

    #[test]
    fn a_window_is_captured_through_its_list_handle() {
        let mut book = Book::default();
        ext(&mut book, 1, "id-1", "app", "one");
        wlr(&mut book, 7, "app", "one", Flags::default());
        assert_eq!(book.ext_key(&ToplevelId("id-1".into()), BOTH), Some(1));
        assert_eq!(book.ext_key(&ToplevelId("nope".into()), BOTH), None);
        let only_wlr = Bound {
            ext: false,
            wlr: true,
        };
        assert_eq!(book.ext_key(&ToplevelId("id-1".into()), only_wlr), None);
    }

    #[test]
    fn a_window_only_the_list_has_is_read_only() {
        let mut book = Book::default();
        ext(&mut book, 1, "id-a", "app", "title");

        let windows = book.snapshot(BOTH, &OutputNames::new());

        assert_eq!(windows.len(), 1);
        assert!(!windows[0].controllable);
        assert_eq!(book.wlr_key(&ToplevelId("id-a".into()), BOTH), None);
    }

    #[test]
    fn without_the_list_the_controlling_protocol_makes_up_identifiers() {
        let only_wlr = Bound {
            ext: false,
            wlr: true,
        };
        let mut book = Book::default();
        wlr(&mut book, 101, "a", "one", Flags::default());
        wlr(&mut book, 102, "b", "two", Flags::default());

        let first = ids(&book, only_wlr);
        assert_eq!(first.len(), 2);
        assert_ne!(first[0], first[1]);
        assert_eq!(
            book.wlr_key(&ToplevelId(first[1].clone()), only_wlr),
            Some(102)
        );

        book.wlr_closed(&101);
        assert_eq!(ids(&book, only_wlr), vec![first[1].clone()]);
    }

    #[test]
    fn windows_with_the_same_title_pair_in_announcement_order() {
        let mut book = Book::default();
        ext(&mut book, 1, "first", "term", "shell");
        ext(&mut book, 2, "second", "term", "shell");
        wlr(&mut book, 101, "term", "shell", Flags::default());
        wlr(&mut book, 102, "term", "shell", Flags::default());

        assert_eq!(book.wlr_key(&ToplevelId("first".into()), BOTH), Some(101));
        assert_eq!(book.wlr_key(&ToplevelId("second".into()), BOTH), Some(102));
    }

    #[test]
    fn a_window_pairs_once_its_title_matches() {
        let mut book = Book::default();
        wlr(&mut book, 101, "app", "new title", Flags::default());
        ext(&mut book, 1, "id-a", "app", "old title");
        assert_eq!(book.wlr_key(&ToplevelId("id-a".into()), BOTH), None);

        book.ext_title(&1, "new title".into());
        book.ext_done(&1);

        assert_eq!(book.wlr_key(&ToplevelId("id-a".into()), BOTH), Some(101));
    }

    #[test]
    fn the_most_recently_activated_window_is_first() {
        let mut book = Book::default();
        for (key, id) in [(1, "a"), (2, "b"), (3, "c")] {
            ext(&mut book, key, id, "app", id);
            wlr(&mut book, key + 100, "app", id, Flags::default());
        }
        assert_eq!(ids(&book, BOTH), ["a", "b", "c"]);

        for key in [102, 103] {
            book.wlr_state(
                &key,
                Flags {
                    activated: true,
                    ..Flags::default()
                },
            );
            book.wlr_done(&key);
        }
        assert_eq!(ids(&book, BOTH), ["c", "b", "a"]);

        // an update of a window that stays activated doesn't move it
        book.wlr_title(&102, "b".into());
        book.wlr_done(&102);
        assert_eq!(ids(&book, BOTH), ["c", "b", "a"]);

        // activated again after losing it does
        book.wlr_state(&103, Flags::default());
        book.wlr_done(&103);
        book.wlr_state(&102, Flags::default());
        book.wlr_done(&102);
        book.wlr_state(
            &102,
            Flags {
                activated: true,
                ..Flags::default()
            },
        );
        book.wlr_done(&102);
        assert_eq!(ids(&book, BOTH), ["b", "c", "a"]);
    }

    #[test]
    fn a_closed_window_leaves_when_both_protocols_have_closed_it() {
        let mut book = Book::default();
        ext(&mut book, 1, "a", "app", "t");
        wlr(&mut book, 101, "app", "t", Flags::default());

        book.wlr_closed(&101);
        assert_eq!(ids(&book, BOTH), ["a"]);
        book.ext_closed(&1);

        assert_eq!(ids(&book, BOTH).len(), 0);
    }

    #[test]
    fn a_window_is_listed_only_once_complete() {
        let mut book = Book::default();
        book.ext_added(1);
        book.ext_identifier(&1, "a".into());

        assert_eq!(ids(&book, BOTH).len(), 0);
    }

    #[test]
    fn the_output_is_the_first_one_the_window_entered_by_name() {
        let mut book = Book::default();
        ext(&mut book, 1, "a", "app", "t");
        book.wlr_added(101);
        book.wlr_app_id(&101, "app".into());
        book.wlr_title(&101, "t".into());
        book.wlr_output_enter(&101, 7);
        book.wlr_done(&101);
        let outputs = OutputNames::from([(7, "HEADLESS-1".to_owned())]);

        assert_eq!(
            book.snapshot(BOTH, &outputs)[0].output.as_deref(),
            Some("HEADLESS-1")
        );
        book.wlr_output_leave(&101, 7);
        assert_eq!(book.snapshot(BOTH, &outputs)[0].output, None);
    }
}
