//! The `Polkit` global of the `@atria` library: the session's authentication agent, for a config
//! that draws the dialog.
//!
//! The [`Polkit`] service publishes one [`PolkitState`] snapshot. While a `Logic` window places
//! [`PolkitAgent`], it registers an object with polkitd
//! (`org.freedesktop.PolicyKit1.Authority.RegisterAuthenticationAgent`) for this process's logind
//! session and implements `org.freedesktop.PolicyKit1.AuthenticationAgent`. For each request it
//! starts polkit's own helper, the setuid `polkit-agent-helper-1` or polkit's socket-activated
//! one ([`Helper`]), relays PAM's questions to the config and the user's answers back, and lets
//! the helper tell polkitd the result. [`PolkitView`] is what the global shows, and
//! `ui/polkit.slint` is generated from it.
//!
//! This crate never checks a password, only polkitd may call the agent, and a [`Secret`] never
//! enters a state or a log.
//!
//! # Notes
//!
//! - **Presented first:** PAM starts only once the dialog was presented.
//! - **Placed:** the agent is registered with polkitd only while a counting `Logic` window places
//!   [`PolkitAgent`]; the object is served and polkitd's name followed from the start, so a call
//!   that arrives meanwhile is answered cancelled.
//! - **No helper before the dialog was seen:** a request is published when it begins, and its
//!   helper starts once a window that shows the global presented a frame on an output
//!   (`Platform::after_presented`), never on a timer: polkit-1's PAM stack can hold a fingerprint
//!   reader or a security key that a touch approves, so PAM must not wait behind a dialog nobody
//!   sees (outputs off, another client's session lock). A request that no window shows for five
//!   seconds is cancelled, together with the queue; one under this shell's own lock waits for the
//!   unlock.
//! - **Recovery:** no helper (neither socket nor setuid file) is `Unavailable`, and
//!   `wait_for_backend` watches the directories it could appear in with inotify (the parents of the
//!   socket and of the setuid locations); another agent for the session (`in use`) is
//!   `Unavailable` too and is looked at again every 30 s, since no event exists for it; polkitd or
//!   logind missing waits for their names. Everything else is `Retry`; a request under way is lost
//!   with the connection, and polkitd cancels it.
//! - **A polkitd that restarts** ends every request and is registered with again.

mod authority;
mod error;
mod helper;
mod identity;
mod machine;
mod server;
mod service;
mod state;
mod view;
mod watch;

pub use error::Error;
pub use helper::Helper;
pub use service::{Backends, Polkit, PolkitConfig};
pub use state::{
    Detail, Identity, Notice, Phase, PolkitState, Prompt, PromptKind, Request, Secret, UserName,
};
pub use view::{
    Answer, Cancel, PolkitAgent, PolkitDetail, PolkitFailureReason, PolkitIdentity, PolkitNotice,
    PolkitPhase, PolkitRequest, PolkitView, SelectIdentity,
};
