//! The helper behind the lock screen's authentication methods: [`program`] is the whole of
//! `atria-lock-auth`, the binary the lock service starts once per conversation of a method. The
//! private `pam` module is the only code the shell's binaries have that talks to libpam.
//!
//! The crate is a dependency of the helper's `main` and of nothing else: rustc links only the
//! crates a binary references, so the shell never loads libpam or PAM's modules. What the service
//! and the helper agree on, the arguments, exit codes and lines, is in atria-lock's
//! [`helper`](atria_lock::helper) module.

mod pam;
pub mod program;
