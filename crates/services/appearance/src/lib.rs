//! The appearance service: the desktop's colour scheme, read from the freedesktop settings portal.
//!
//! [`Appearance`] is an actor on atria-core's runtime and publishes one [`ColorScheme`]. The
//! crate also owns the `Appearance` global of the `@atria` library: [`AppearanceView`] is what it
//! shows, and `ui/appearance.slint` is generated from it. The session bus is given at
//! construction, and D-Bus types stay private.
//!
//! # Notes
//!
//! - **Source:** `org.freedesktop.portal.Settings` on the session bus (xdg-desktop-portal, whose
//!   backend reads GNOME's or KDE's setting). A run follows `SettingChanged` for the colour scheme
//!   (the bus delivers no other setting), then reads
//!   `ReadOne("org.freedesktop.appearance", "color-scheme")`, or `Read` where the portal is older
//!   (version 1, whose reply is wrapped in a second variant). A change of the setting arrives as
//!   the signal; nothing polls, and a service nothing imports never connects. The signal and the
//!   portal's owner are followed whether or not a window reads the scheme: a theme read at the
//!   first frame must not flash the default.
//! - **Accent colour:** the portal's `accent-color` is not read: the library has no colour type for
//!   a view to carry it in.
//! - **No scheme:** a portal that answers `NotFound` (none of its backends has the key), or has no
//!   Settings interface, has no preference: the global is available with `no-preference`.
//! - **Recovery:** no portal (not installed, or not activatable) is `Unavailable`, and
//!   `wait_for_backend` resolves when it appears; the global keeps its defaults meanwhile. A bus
//!   that can't be reached, an answer that isn't a number, or a closed connection is `Retry`.
//!   The signal stream outlives a portal restart, so the portal's name has an `Owners` follow: a
//!   new owner is asked again, since the old one's signals are lost and the new one sends none for
//!   the current value.

mod error;
mod portal;
mod service;
mod state;

pub use error::Error;
pub use service::{Appearance, Backends};
pub use state::{AppearanceView, ColorScheme};
