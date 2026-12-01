//! The published state: the request being answered, and how many wait behind it.

use std::fmt;

/// A login name, as polkit's helper and PAM know it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserName(pub String);

impl fmt::Display for UserName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

pub use atria_core::Secret;

/// A user who may authenticate a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The login name, which [`SelectIdentity`](crate::SelectIdentity) takes.
    pub name: UserName,
    /// The name to show: the account's full name (the first field of its GECOS), or its login name
    /// where that's empty.
    pub label: String,
}

/// A fact about the request that polkit or the requesting program gave, such as the command
/// `pkexec` runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    /// The key, such as `polkit.message` or `command_line`.
    pub key: String,
    /// The value.
    pub value: String,
}

/// Something PAM said during a request that needs no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Whether it reports a problem rather than what to do next.
    pub error: bool,
    /// The message.
    pub text: String,
}

/// A question PAM asks through the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// Whether the answer shows as typed.
    pub kind: PromptKind,
    /// The question, such as `Password:`, trimmed.
    pub text: String,
}

/// Whether the answer to a [`Prompt`] shows as typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    /// The answer may show, such as a user name or a one-time code.
    Visible,
    /// The answer is hidden, such as a password.
    Secret,
}

/// Where the request stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The helper is starting, or PAM hasn't asked yet. The helper starts once the dialog was
    /// presented on an output, so this lasts as long as the dialog is out of sight.
    Starting,
    /// PAM asks a question, which [`Answer`](crate::Answer) answers.
    Prompt(Prompt),
    /// An answer was sent; PAM is checking it, which takes seconds after a refusal.
    Checking,
    /// The helper ended without accepting or refusing an answer, such as for a locked account or
    /// a broken helper: the request's `error` says what it said. Only
    /// [`Cancel`](crate::Cancel) or another identity ends it.
    Failed,
}

/// The request being answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Counts up with every request, from 1: the actions that answer it carry it, so one typed for
    /// a request that polkitd replaced meanwhile is dropped.
    pub id: u64,
    /// What polkit asks to authorize, such as `org.freedesktop.policykit.exec`.
    pub action_id: String,
    /// The text polkit gives for the action, such as "Authentication is needed to run /bin/true
    /// as the super user".
    pub message: String,
    /// The action's icon name; empty without one.
    pub icon: String,
    /// What else polkit knows about the request, sorted by key.
    pub details: Vec<Detail>,
    /// The users who may authenticate it, in polkit's order; never empty.
    pub identities: Vec<Identity>,
    /// The user being authenticated, one of the identities: the user the shell runs as where that
    /// is one, else the first.
    pub identity: UserName,
    /// Where the request stands.
    pub phase: Phase,
    /// What PAM said that needs no answer, oldest first, such as `Place your finger on the
    /// reader`; empty until it says something, and again after an answer was sent or another
    /// identity was picked.
    pub notices: Vec<Notice>,
    /// What PAM last said about a problem, such as `Authentication failure`, or why the helper
    /// ended; cleared like `notices`.
    pub error: String,
    /// How many answers PAM refused since this identity was chosen; 0 again after another identity
    /// is picked or the session was locked.
    pub failures: u32,
}

/// The polkit service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolkitState {
    /// The request being answered; `None` while nothing asks.
    pub request: Option<Request>,
    /// How many more requests wait behind it.
    pub queued: u32,
}
