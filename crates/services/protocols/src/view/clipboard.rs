//! The `Clipboard` global: the selection and a history of what was copied. Text is a [`Text`]
//! from the service to the config's actions, so a `Debug` of any of it prints a length and
//! never the contents.

use atria_core::UnavailableReason;
use atria_core::definition::{Action, Activity, Project, Shape, View};

use crate::ProtocolsState;
use crate::clipboard::DEFAULT_QUOTA;
use crate::state::{ClipboardEntry, ClipboardKind, EntryId, Mimes, Selection, Text};

/// The current selection.
#[derive(Debug, Clone, PartialEq, Shape)]
#[shape(name = "ClipboardSelection")]
pub struct ClipboardSelectionRow {
    /// What the selection is, by the formats it offers.
    pub kind: ClipboardKind,
    /// The formats the owner offers, in the owner's order, such as `text/plain;charset=utf-8`.
    pub mime_types: Mimes,
    /// The text, empty without `has-text`.
    #[shape(
        has_doc = "Whether `text` is known: a `text` selection the owner has written out, within 4 MiB."
    )]
    pub text: Option<Text>,
    /// The size in bytes.
    #[shape(
        has_doc = "Whether `size` is known: the text, or an image once it was counted (up to 64 MiB)."
    )]
    pub size: Option<f64>,
}

impl Default for ClipboardSelectionRow {
    fn default() -> Self {
        Self {
            kind: ClipboardKind::Other,
            mime_types: Mimes::default(),
            text: None,
            size: None,
        }
    }
}

/// One entry of the history.
#[derive(Debug, Clone, PartialEq, Shape)]
#[shape(name = "ClipboardEntry")]
pub struct ClipboardEntryRow {
    /// Unique and never reused while the shell runs: what the actions take.
    pub id: EntryId,
    /// Whether the entry is pinned: it stays when the quota evicts and `clear-history` runs.
    pub pinned: bool,
    /// When it was last copied, in seconds since the Unix epoch (`Clock.now`'s unit).
    pub time: f64,
    /// Never `secret`: those are not kept.
    pub kind: ClipboardKind,
    /// The formats the owner offered.
    pub mime_types: Mimes,
    /// The text of a `text` entry; empty for the others, which keep their formats and size only.
    pub text: Text,
    /// The size in bytes.
    pub size: f64,
}

/// The clipboard's selection, and a history of what was copied, on any compositor with
/// `ext-data-control-v1` or `wlr-data-control`, from the protocols service.
///
/// Reading the selection asks its owner to write it out, which wakes the owner at every copy:
/// nothing is read, and nothing kept, unless a counting window reads it. Clipboard contents
/// never reach a log or a disk; the history lives in memory and is gone when no
/// `ClipboardHistory` is placed.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Clipboard",
    availability,
    available_doc = "Whether the service reaches the compositor and the compositor has a data control protocol and a seat; `availability` is `not-supported` when it hasn't. The rest is empty while it isn't."
)]
pub struct ClipboardView {
    /// The selection; meaningful while `has-selection`.
    #[view(has_doc = "Whether something is selected.", watched)]
    pub selection: Option<ClipboardSelectionRow>,
    /// The history, newest copy first: every pinned entry, unpinned text within the quota and at
    /// most 500 entries, and other unpinned entries as their formats and size, at most 100. A copy
    /// that is in the history already moves to the front.
    #[view(key = id, long, activity = ClipboardHistory)]
    pub history: Vec<ClipboardEntryRow>,
}

impl Project<ProtocolsState> for ClipboardView {
    fn project(state: &ProtocolsState, (): &()) -> Self {
        let clipboard = &state.clipboard;
        Self {
            selection: clipboard.selection.as_ref().map(selection),
            history: clipboard.history.iter().map(entry).collect(),
        }
    }

    fn unavailable(state: &ProtocolsState) -> Option<UnavailableReason> {
        super::needs_protocol(state.clipboard.supported)
    }
}

/// Keeps the history of what is copied, from every selection, while it exists, also while every
/// bar is hidden: a copy made then would otherwise be lost.
#[derive(Debug, Clone, PartialEq, Activity)]
#[activity(logic)]
pub struct ClipboardHistory {
    /// The most unpinned text the history keeps, in bytes; older entries go to fit it. The
    /// largest of every element's. A quota that is negative, not a number or a
    /// petabyte or more is 1 MiB.
    #[join(max)]
    pub quota: f64,
}

impl Default for ClipboardHistory {
    fn default() -> Self {
        Self {
            quota: bytes(DEFAULT_QUOTA),
        }
    }
}

impl ClipboardHistory {
    /// The quota in whole bytes, within a petabyte; the default for one that isn't a number or is
    /// negative.
    pub(crate) fn quota_bytes(&self) -> u64 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a quota is a whole, non-negative number of bytes; the range is checked"
        )]
        if self.quota >= 0.0 && self.quota.is_finite() && self.quota < 1e15 {
            self.quota as u64
        } else {
            DEFAULT_QUOTA
        }
    }
}

/// Makes `text` the selection.
///
/// It needs no read of the clipboard: the service opens what it needs for the write, and serves
/// the text until another client copies something (only the one selection the shell set is kept,
/// in memory).
///
/// Does nothing, and logs a warning, while `available` is false.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = none)]
pub struct SetText {
    /// What to copy.
    pub text: Text,
}

/// Makes the text of the history entry `entry-id` the selection, served as `set-text`'s. Does
/// nothing for an entry that isn't `text`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Copy {
    /// The entry's `id`.
    pub entry_id: EntryId,
}

/// Pins or unpins the history entry `entry-id`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = entry_id)]
pub struct SetPinned {
    /// The entry's `id`.
    pub entry_id: EntryId,
    /// Whether it is pinned.
    pub pinned: bool,
}

/// Drops the history entry `entry-id`, pinned or not.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Remove {
    /// The entry's `id`.
    pub entry_id: EntryId,
}

/// Drops the unpinned history entries.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct ClearHistory;

/// A size in bytes as the library's `float`.
fn bytes(count: u64) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "sizes stay far below 2^53")]
    {
        count as f64
    }
}

fn selection(selection: &Selection) -> ClipboardSelectionRow {
    ClipboardSelectionRow {
        kind: selection.kind,
        mime_types: selection.mime_types.clone(),
        text: selection.text.clone(),
        size: selection.size.map(bytes),
    }
}

fn entry(entry: &ClipboardEntry) -> ClipboardEntryRow {
    ClipboardEntryRow {
        id: entry.id,
        pinned: entry.pinned,
        time: bytes(entry.time),
        kind: entry.kind,
        mime_types: entry.mime_types.clone(),
        text: entry.text.clone(),
        size: bytes(entry.size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quota_is_whole_bytes_within_a_petabyte() {
        let quota = |quota| ClipboardHistory { quota }.quota_bytes();
        assert_eq!(quota(4096.0), 4096);
        assert_eq!(quota(0.0), 0);
        for bad in [-1.0, f64::NAN, f64::INFINITY, 1e16] {
            assert_eq!(quota(bad), DEFAULT_QUOTA);
        }
    }

    #[test]
    fn the_history_rows_share_the_texts_of_the_state() {
        let text = Text("copied".into());
        let history = vec![ClipboardEntry {
            id: EntryId(7),
            pinned: false,
            time: 5,
            kind: ClipboardKind::Text,
            mime_types: Mimes::default(),
            text: text.clone(),
            size: 6,
        }];
        let state = ProtocolsState {
            clipboard: std::sync::Arc::new(crate::ClipboardState {
                supported: Some(true),
                history,
                ..crate::ClipboardState::default()
            }),
            ..ProtocolsState::default()
        };

        let view = ClipboardView::project(&state, &());

        assert!(std::sync::Arc::ptr_eq(&view.history[0].text.0, &text.0));
    }
}
