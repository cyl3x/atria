//! The runtime as a library: a shell is a [`Shell`] built from services and run on a config
//! directory of Slint files (`shell.slint` and what it imports). [`Shell::builder`] starts with
//! the built-in services; [`ShellBuilder::service`] adds one, a built-in's or an outside
//! crate's, with its config, so a custom shell is a `main` of a few lines.
//!
//! The config's windows reach the services' globals through the bridge: a service runs while a
//! loaded window references one of its globals, does its costly work while a counting window
//! reads, asks or places something of it, and its state is shown in every window at once. This
//! API is unstable: 1.0 promises the Slint API, IPC, settings, lints and Nix options, not the
//! crates.
//!
//! [`Shell::check`] and [`Shell::lint`] are `atria check`: a config compiled and its windows
//! created without a display or services, and the pitfalls that compile fine ([`Lint`]).
//!
//! A shell's `main` calls [`run_helper`] first, for the services that start the shell's own
//! binary as a helper, and installs a log subscriber ([`logging::init`]) before [`Shell::run`].

mod areas;
mod bridge;
mod check;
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
pub use helper::run_helper;
pub use lints::Lint;
pub use reference::Page;
pub use shell::{Error, Shell, ShellBuilder};
