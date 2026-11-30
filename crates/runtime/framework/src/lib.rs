//! The config's windows on screen, as the runtime drives them: one window per output for
//! `per-output` kinds, show and hide by namespace, lock windows, the IPC socket, and the config
//! and settings watcher.
//!
//! It is independent of how a config is compiled: no slint-interpreter here. The windows come
//! through [`WindowKind`] and [`ShellWindow`], which the runtime implements, and the runtime
//! decides when a config loads or reloads.
//!
//! - [`Surfaces`] owns the windows, places them through the Wayland platform, and tells the runtime
//!   when the windows of a load have drawn ([`Surfaces::after_settled`]).
//! - [`Settings::load`] reads `settings.toml` and reports what is wrong in it as a [`Problem`].
//! - The [`Watcher`] tells the runtime when the config or the settings changed.
//! - [`ipc`] serves the socket `atria msg` talks to.
//! - [`library`] embeds the hand-written files of the `@atria` library that configs import, and
//!   [`models`] keeps Slint models in place across updates.

mod document;
mod error;
pub mod ipc;
pub mod library;
pub mod models;
mod problem;
mod settings;
mod surfaces;
mod watch;

pub use error::Error;
pub use problem::{Position, Problem};
pub use settings::{RUNTIME_KEY, RUNTIME_TABLES, Setting, Settings};
pub use surfaces::{
    Answer, Costs, Deliver, Input, Placement, ShellWindow, Surfaces, WindowId, WindowKind,
    WindowRole,
};
pub use watch::{Changes, WatchPaths, Watcher};
