//! The published state.

use std::time::Duration;

use atria_core::definition::Shape;

/// Where the lock stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Shape)]
pub enum LockPhase {
    /// The session isn't locked.
    #[default]
    Unlocked,
    /// A lock was asked for (`lock`, `loginctl lock-session`, a suspend): the `LockWindow`s are
    /// being shown, and the session isn't locked until the compositor says so.
    Locking,
    /// The compositor locked the session: it shows nothing but the `LockWindow`s, and the
    /// authentication methods run.
    Locked,
    /// A method accepted and the compositor is unlocking the session. The service unlocks the
    /// compositor only in this phase.
    Unlocking,
}

/// Where one passive authentication method stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Shape)]
#[shape(name = "LockMethodState")]
pub enum MethodState {
    /// Nothing runs: the session isn't locked or the machine sleeps, or the method waits out the
    /// time between two of its conversations.
    #[default]
    Idle,
    /// A conversation runs; `message` is its last message.
    Active,
    /// The last conversation ended without a verdict worth stopping for (a refusal, a timeout):
    /// the next key, pointer or touch event on a lock window starts another.
    Paused,
    /// The method can't check now (no reader, nothing enrolled, in use, a broken stack): tried
    /// again when an answer is sent or the machine wakes up.
    Unavailable,
    /// Three conversations were refused in this lock: it doesn't start again before the next
    /// lock.
    Exhausted,
}

/// What kind of message a PAM module sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MessageKind {
    /// A cue for the user, such as "place your finger on the reader".
    #[default]
    Info,
    /// A hint or a failure, such as "failed to match fingerprint".
    Error,
}

/// A message of a conversation, as the PAM module sent it: one line of at most 200 characters, in
/// the language the module chose.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Notice {
    /// Whether it cues the user or reports a problem.
    pub kind: MessageKind,
    /// The text.
    pub text: String,
}

/// The question the typed method asks now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prompt {
    /// The label PAM gave it, or the method's own before it asks.
    pub label: String,
    /// Whether what is typed is shown.
    pub echo: bool,
}

/// One passive method as the lock shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodStatus {
    /// Its name, such as `fingerprint`.
    pub id: String,
    /// What the user sees.
    pub label: String,
    /// Where it stands.
    pub state: MethodState,
    /// Its last PAM message.
    pub message: Option<Notice>,
}

/// Why a lock or an attempt to unlock failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockFailure {
    /// The answer was refused.
    WrongSecret,
    /// The answer couldn't be checked.
    Error,
    /// The check didn't end in time.
    TimedOut,
    /// The compositor refused to lock.
    Refused,
}

/// The lock service's state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockState {
    /// Where the lock stands.
    pub phase: LockPhase,
    /// Whether the typed method is checking what was sent.
    pub checking: bool,
    /// Whether the typed method waits at a later question than its first: the first answer starts
    /// it, so this is false before it.
    pub awaiting: bool,
    /// Why the last lock or attempt failed; `None` after a new one began.
    pub failure: Option<LockFailure>,
    /// The answers refused or unchecked since the session locked.
    pub failures: u32,
    /// Another client has the keyboard, so what is typed at the lock screen goes to it.
    pub keyboard_elsewhere: bool,
    /// How long answers are refused still, as of this snapshot: zero when they are taken.
    pub retry_in: Duration,
    /// The typed method's question.
    pub prompt: Prompt,
    /// What the typed method's modules said, oldest first; kept after a failure and cleared when
    /// the next attempt begins.
    pub notices: Vec<Notice>,
    /// The passive methods.
    pub methods: Vec<MethodStatus>,
}
