//! The lock service: locking the session, and unlocking it through the authentication methods the
//! administrator set up, for a config with a `LockWindow`.
//!
//! [`Lock`] is an actor on atria-core's runtime and publishes one [`LockState`]. It owns the
//! lock's state machine, locks on logind's request (`loginctl lock-session`, and before the
//! machine sleeps, with a delay inhibitor), sets logind's `LockedHint` on the session while it is
//! locked (apps follow it, and `atria-inhibit` serves it as `org.freedesktop.ScreenSaver`'s
//! `GetActive`), and keeps a marker file so that a restarted shell locks again. Locking and
//! unlocking the compositor happen on the UI thread, which the service asks through
//! [`Ui`](atria_core::ui::Ui) and which reports the compositor's lock back. The crate also owns
//! the `Lock` global of the `@atria` library: [`LockView`] is what it shows, and `ui/lock.slint`
//! is generated from it.
//!
//! # Notes
//!
//! - **Security model:** nothing but a method's authentication success unlocks. A callback of the
//!   global can lock, and send text to the typed method; none unlocks, and no internal action
//!   exists. A lock is made only when it can be unlocked: while the helper or the typed method's
//!   PAM service is missing the service is unavailable and locks nothing. A
//!   [`Secret`](atria_core::Secret) never enters a state or a log.
//! - **Methods:** each is one PAM service and one helper process, `atria-lock-auth --method
//!   [--passive] SERVICE` ([`helper`]), run in parallel while the session is locked, because PAM's
//!   modules are not thread-safe. The first success unlocks and ends the others. A helper is
//!   stopped by closing its pipes, waiting 500 ms, and killing its process group, so a program a
//!   module started in a session of its own (`pam_exec`, a camera script) ends with it. The
//!   methods come from `[atria.lock.methods.<id>]` of `settings.toml` ([`methods::from_settings`]):
//!   `label`, `passive`, `pam-service`; without any, one typed `password` method on the PAM
//!   service `atria-lock`.
//! - **Typed method:** exactly one, the password. It starts when the first answer comes: before
//!   it no helper, timer or deadline exists. The helper asks questions, one line each, and each
//!   answer is one line back, so a stack that asks a code after the password is answered in
//!   turn. A started conversation is bounded by 60 s. After five wrong answers in a lock the next
//!   ones wait 30 s, doubling to ten minutes; `pam_faillock` in its stack counts too.
//! - **Passive methods:** a fingerprint reader, a camera, a security key. They run while the
//!   session is locked, whether or not a window reads `methods`, restart on activity at least
//!   2 s after the last start and 1.5 s after a stop (a fingerprint daemon frees its claim
//!   late), and are exhausted after three refusals. Their stacks must not contain
//!   `pam_faillock`, in the file or any file it includes: a conversation nobody is at would
//!   count toward locking the password out. A method whose stack does is unavailable and never
//!   started.
//!   A passive method answers every question with an error, so a stack that asks for typed
//!   text ends as a failure.
//! - **Reload:** the service outlives a reload of the config. A reload while locked keeps the
//!   password path, which needs no window, and the passive methods go on running.
//! - **Marker:** `locked` in the shell's runtime directory, which is made private (mode 0700); the
//!   file is mode 0600. It exists from the moment a lock is asked for until the compositor has
//!   unlocked, and is written by a thread of its own, one request after the other.
//! - **logind:** a connection that fails or ends is tried again after 1 s, doubling to a
//!   minute.

mod driver;
mod error;
pub mod helper;
mod logind;
mod machine;
mod marker;
pub mod methods;
mod milestones;
mod service;
mod state;
mod view;
mod watch;

pub use error::Error;
pub use methods::{MethodSpec, Timing};
pub use service::{Backends, Lock, LockConfig};
pub use state::{
    LockFailure, LockPhase, LockState, MessageKind, MethodState, MethodStatus, Notice, Prompt,
};
pub use view::{
    Answer, Lock as LockAction, LockFailureReason, LockMethodView, LockNotice, LockView,
};
