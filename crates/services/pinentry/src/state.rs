//! The published state: the request being asked, and how many wait behind it.

use crate::request::{Ask, Mode};

/// The request the user is being asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Counts up with every request, so a dialog can tell one from the next and clear its fields.
    pub id: u64,
    /// What gpg-agent asked.
    pub ask: Ask,
    /// gpg-agent's score for the passphrase typed so far (`-100` to `100`, negative: poor); `None`
    /// until one was asked for.
    pub quality: Option<i32>,
    /// Seconds since the epoch at which the request gives up; `None` without a timeout.
    pub ends_at: Option<u64>,
    /// The name of the process gpg-agent says it asks for (`/proc/<pid>/comm`), the pid itself
    /// where that can't be read; `None` for a request that came without gpg-agent's `owner`.
    pub requested_by: Option<String>,
    /// Whether the dialog may offer to save the passphrase in the Secret Service: a request for
    /// a passphrase that isn't new, whose key gpg-agent named, with a Secret Service on the bus.
    pub store_offered: bool,
}

impl Request {
    /// What kind of answer is wanted.
    pub fn mode(&self) -> Mode {
        self.ask.mode()
    }
}

/// The pinentry service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PinentryState {
    /// The request being asked; `None` while nothing asks.
    pub request: Option<Request>,
    /// How many more requests wait behind it.
    pub queued: u32,
}
