//! The runtime as a library: a [`Shell`] built from services runs a config directory of Slint
//! files (`shell.slint` and what it imports).
//!
//! [`Shell::builder`] starts with the built-in services; [`ShellBuilder::service`] adds one, with
//! its config, so a custom shell is a `main` of a few lines. A service runs while a loaded window
//! references one of its globals. This API is unstable: 1.0 promises the Slint API, IPC,
//! settings, lints and Nix options, not the crates.
//!
//! [`Shell::check`] is `atria check`: the config compiled and its windows created without a
//! display or services, and the pitfalls that compile fine.
//!
//! A shell's `main` calls [`run_helper`] first and installs a log subscriber
//! ([`logging::init`]) before [`Shell::run`].

mod areas;
mod bridge;
pub mod check;
mod commands;
mod config;
mod deferrals;
mod elements;
mod error_surface;
mod heap;
mod helper;
mod keys;
mod library;
mod lints;
mod lock_keys;
pub mod logging;
mod navigation;
mod recent_log;
mod reference;
mod registry;
mod services;
mod shared;
mod shell;
mod stats;
mod test_events;
mod ui;
mod watchdog;

pub use atria_core::ui::Ui;
pub use atria_protocols::InputMethodPolicy;
pub use atria_wayland::Renderer;
pub use check::{Checked, Measured};
pub use heap::configure as configure_heap;
pub use helper::run_helper;
pub use reference::Page;
pub use shell::{Error, Shell, ShellBuilder};

/// The page of `atria check`'s lints, for `atria docs`.
pub fn lint_reference() -> Page {
    lints::reference_page()
}
