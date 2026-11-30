//! The lock service: locks the session and unlocks it through the authentication methods the
//! administrator set up, for a config with a `LockWindow`.
//!
//! [`Lock`] publishes one [`LockState`] and owns the lock's state machine. It locks on logind's
//! request (`loginctl lock-session`, or the machine going to sleep, held by a delay inhibitor),
//! sets logind's `LockedHint` while locked, and keeps a marker file so that a restarted
//! shell locks again. The UI thread locks and unlocks the compositor: the service asks through
//! [`Ui`](atria_core::ui::Ui) and the UI thread reports the compositor's lock back. The crate also
//! owns the `Lock` global of the `@atria` library: [`LockView`] is what it shows, and
//! `ui/lock.slint` is generated from it.
//!
//! - **Security model:** only a method's authentication success unlocks. The global's callbacks can
//!   lock and send text to the typed method; none unlocks, and no internal action exists. A lock
//!   is made only when it can be unlocked: while the helper or the typed method's PAM service is
//!   missing, the service is unavailable and locks nothing. A [`Secret`](atria_core::Secret) never
//!   enters a state or a log.
//! - **Methods:** each is one PAM service and one helper process, `atria-lock-auth --method
//!   [--passive] SERVICE` ([`helper`]). They run in parallel while the session is locked, because
//!   PAM's modules are not thread-safe. The first success unlocks and ends the others. A helper
//!   is stopped by closing its pipes, waiting 500 ms and killing its process group, so a program
//!   a module started in a session of its own (`pam_exec`, a camera script) ends with it. The
//!   methods come from `[atria.lock.methods.<id>]` of `settings.toml`
//!   ([`methods::from_settings`]); without any, one typed `password` method on the PAM service
//!   `atria-lock`.
//! - **Typed method:** the password. It starts with the first answer; before it no helper, timer or
//!   deadline exists. The helper asks one question per line and takes one line per answer, so a
//!   stack that asks a code after the password is answered in turn. A started conversation ends
//!   after 60 s. After five wrong answers in a lock the next ones wait 30 s, doubling to ten
//!   minutes; `pam_faillock` in its stack counts too.
//! - **Passive methods:** a fingerprint reader, a camera, a security key. They run while the
//!   session is locked, whether or not a window reads `methods`, restart on activity at least 2 s
//!   after the last start and 1.5 s after a stop (a fingerprint daemon frees its claim late), and
//!   are exhausted after three refusals. A passive method answers every question with an error.
//!   Its stack must not contain `pam_faillock`, in the file or any file it includes: a
//!   conversation nobody is at would count toward locking the password out. A method whose stack
//!   does is unavailable and never started.
//! - **Reload:** the service outlives a reload of the config. A reload while locked keeps the
//!   password path, which needs no window, and the passive methods go on running.
//! - **Marker:** the file `locked` in the shell's runtime directory, which is made private (mode
//!   0700); the file is mode 0600. It exists from the moment a lock is asked for until the
//!   compositor has unlocked. A thread of its own writes it, one request after the other.
//! - **logind:** a connection that fails or ends is tried again after 1 s, doubling to a minute.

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
