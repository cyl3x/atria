//! What a request is, and the lines the pinentry program and the service exchange on the socket.
//!
//! The socket carries JSON lines, one message each. Passphrases cross it only as a [`Secret`],
//! on the user's own socket in their private runtime directory.

use serde::{Deserialize, Serialize};

pub use atria_core::Secret;

/// What a request asks of the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    /// A passphrase or PIN (`GETPIN`).
    Pin,
    /// A question with an OK and a cancel button, and a third one when the request has a label for
    /// it (`CONFIRM`).
    Confirm,
    /// A message with one button (`MESSAGE`, `CONFIRM --one-button`).
    Message,
}

/// A request, as gpg-agent described it before the command that asks.
///
/// An empty text is one gpg-agent didn't set: the config shows its own wording.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    /// What kind of answer is wanted; `None` where the request didn't say (see [`Ask::mode`]).
    pub mode: Option<Mode>,
    /// `SETTITLE`: the window's title.
    pub title: String,
    /// `SETDESC`: what the request is about, such as the key being unlocked.
    pub description: String,
    /// `SETPROMPT`: the label of the passphrase field.
    pub prompt: String,
    /// `SETERROR`: why the last answer was refused, such as `Bad Passphrase (try 2 of 3)`.
    pub error: String,
    /// `SETOK`: the OK button's label.
    pub ok: String,
    /// `SETCANCEL`: the cancel button's label.
    pub cancel: String,
    /// `SETNOTOK`: the third button's label of a confirmation; `None` for a request with two.
    pub not_ok: Option<String>,
    /// `SETREPEAT`: the label of the second field that must match the first, for a new passphrase;
    /// `None` when the request has none.
    pub repeat: Option<String>,
    /// `SETREPEATERROR`: what to say when the two fields differ; empty for the config's wording.
    pub repeat_error: String,
    /// `SETQUALITYBAR`: the label of the passphrase strength bar; `None` when there is none.
    pub quality_bar: Option<String>,
    /// `SETTIMEOUT`: seconds until the request gives up; 0 waits.
    pub timeout: u32,
    /// `OPTION owner=PID/UID host`: the process gpg-agent says it asks for. Only gpg-agent's word:
    /// anything that connects to the socket can claim another, so it is shown as a hint of who asks
    /// and decides nothing. `None` for a request that came without it.
    #[serde(default)]
    pub owner: Option<u32>,
    /// `SETKEYINFO`: what the Secret Service stores this request's passphrase under (the
    /// `keygrip` attribute of schema `org.gnupg.Passphrase`). Set only for a passphrase request
    /// that may be answered from there: gpg-agent sent `OPTION allow-external-password-cache` and
    /// a keyinfo. The service takes it out of the request before it publishes it.
    #[serde(default)]
    pub cache_key: Option<String>,
}

impl Ask {
    /// The mode, [`Mode::Pin`] where the request didn't say.
    pub fn mode(&self) -> Mode {
        self.mode.unwrap_or(Mode::Pin)
    }
}

/// The user's answer, as the service gives it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    /// The passphrase; `repeated` when the request had a second field and the two agreed.
    Pin {
        /// What was typed.
        pin: Secret,
        /// Whether a repeat field was asked and matched.
        repeated: bool,
    },
    /// OK was chosen.
    Confirmed,
    /// The third button of a confirmation was chosen.
    NotConfirmed,
    /// The user cancelled.
    Cancelled,
    /// The shell can't show the request: no window places the agent. The text is the reason.
    Refused(String),
}

/// From the pinentry program to the service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToShell {
    /// Asks whether a shell listens here, before anything else.
    Hello,
    /// Asks the user; answered once with [`ToProgram::Answer`], or never if the connection ends.
    Ask(Box<Ask>),
    /// The score gpg-agent gave a passphrase (`-100` to `100`, negative: poor) for the one
    /// [`ToProgram::CheckQuality`] sent.
    Quality(i32),
}

/// From the service to the pinentry program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToProgram {
    /// The answer to [`ToShell::Hello`]: a shell listens, and asks the user for requests.
    Welcome,
    /// The user's answer to the [`ToShell::Ask`].
    Answer(Reply),
    /// Asks gpg-agent how good this passphrase is, which only it can say.
    CheckQuality(Secret),
    /// The user started to answer: the request stops giving up when its timeout is up.
    StopTimeout,
}
