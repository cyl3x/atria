//! The `Pinentry` global of the `@atria` library: GnuPG's passphrase and PIN requests, asked by
//! the running shell.
//!
//! gpg-agent runs a pinentry program and speaks the Assuan protocol to it. Ours, the
//! `pinentry-atria` program ([`program`]), connects to the shell's socket instead of drawing a
//! window. The [`Pinentry`] service runs in the shell, listens on that socket while a `Logic`
//! window places [`PinentryAgent`], and publishes one [`PinentryState`] snapshot. [`PinentryView`]
//! is what the global shows, and `ui/pinentry.slint` is generated from it.
//!
//! A passphrase request that gpg-agent allows an external cache for is first looked up in the
//! Secret Service (the `KeePassXC` or GNOME Keyring the user runs), as pinentry-gnome3 does; see
//! [`Pinentry`]. The pinentry program only forwards the cache key: the lookup is the shell's. The
//! session is `plain`, so the secret crosses the session bus unencrypted, which any process of
//! the user could ask for as well.
//!
//! A [`Secret`] never enters a state or a log, a request is kept only while it is asked, and only
//! the user's own processes reach the socket.
//!
//! # Notes
//!
//! - **Placed:** the socket exists only while a counting `Logic` window places
//!   [`PinentryAgent`]; the program finds none otherwise and runs its fallback pinentry, or
//!   refuses. A request that waits when the agent stops being placed is refused.
//! - **The lock:** a request that arrives under the session lock waits for the unlock, and none
//!   shows meanwhile.

mod assuan;
mod client;
mod error;
pub mod program;
mod request;
mod secret_service;
mod service;
mod state;
mod view;

pub use error::Error;
pub use request::{Ask, Mode, Reply, Secret, ToProgram, ToShell};
pub use service::{Backends, Pinentry, PinentryConfig, QUALITY_PAUSE};
pub use state::{PinentryState, Request};
pub use view::{
    Answer, Cancel, CheckQuality, Confirm, PinentryAgent, PinentryFailureReason, PinentryMode,
    PinentryRequest, PinentryView, StopTimeout,
};
