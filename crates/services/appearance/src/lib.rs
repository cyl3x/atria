//! The desktop's colour scheme, read from the freedesktop settings portal.
//!
//! [`Appearance`] publishes one [`ColorScheme`]; [`AppearanceView`] is what the `Appearance` global
//! shows of it, and `ui/appearance.slint` is generated from it. [`Backends`] gives the session bus.
//!
//! The service follows the portal's `SettingChanged` signal and the portal's bus owner whether or
//! not a window reads the scheme, so a theme read at the first frame doesn't flash the default. A
//! new owner is asked again: it sends no signal for the current value. The portal's `accent-color`
//! isn't read.
//!
//! # Recovery
//!
//! - A portal that answers `NotFound`, or has no Settings interface, has no preference: the global
//!   is available with `no-preference`.
//! - No portal on the bus (not installed, or not activatable) is `Unavailable`;
//!   `wait_for_backend` resolves when it appears, and the global keeps its defaults meanwhile.
//! - An unreachable bus, an answer that isn't a number, or a closed connection is `Retry`.

mod error;
mod portal;
mod service;
mod state;

pub use error::Error;
pub use service::{Appearance, Backends};
pub use state::{AppearanceView, ColorScheme};
