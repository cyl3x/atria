//! The D-Bus pieces every service on a bus shares.
//!
//! Owns the bus connection ([`Bus`]), following bus names ([`Owners`], [`wait_any`], [`activate`]),
//! this process's logind session ([`own_session`]), the property mirror ([`Mirror`]), starting
//! applications in scopes of the user's systemd ([`Launcher`]), whether a caller is sandboxed
//! ([`is_sandboxed`], and [`flatpak_app_id`] for a process), the bound on a call the connection
//! doesn't bound ([`answered`]) and the lenient reader of `a{sv}` entries ([`Lenient`]). The
//! [`Mirror`] and [`Owners`] are poll-shaped sources (`poll_changed`) for the actor runtime. It
//! doesn't own any service's own calls: those stay in the service crate, on proxies that don't
//! cache properties.
//!
//! # zbus types
//!
//! This crate's interface uses zbus's types where a service holds them anyway, from its own proxies
//! and calls: [`Bus::connection`] is the connection to build proxies on, [`broken`], [`timed_out`]
//! and [`absent`] classify the `zbus::Error` a proxy call returns, [`own_session`] returns zbus's
//! result, [`Key`] names an owner by `OwnedUniqueName`, [`Changes::signals`] are zbus messages, and
//! [`Owners::owner`] is an `OwnedUniqueName`. Wrapping them would only make a service convert back.
//! A service crate depends on `zbus` itself (the `#[proxy]` macro names it in what it expands to,
//! so a re-export couldn't replace that); the workspace pins one version for all of them. A service
//! still never puts a zbus type in its own public interface.

mod address;
mod bus;
mod error;
mod filtered;
mod launcher;
mod mirror;
mod owners;
mod sandbox;
mod session;
mod variant;

pub use address::{session_bus_address, system_bus_address};
pub use bus::{Bus, METHOD_TIMEOUT, answered, call_no_autostart};
pub use error::{Error, absent, broken, error_name, failure, timed_out};
pub use launcher::{Launched, Launcher, clear_unit_environment};
pub use mirror::{Changes, Key, Mirror, Props};
pub use owners::{Name, Owners, activate, any_bus_name, every_bus_name, wait_any};
pub use sandbox::{Sandbox, flatpak_app_id, is_sandboxed, sandbox_of};
pub use session::own_session;
pub use variant::{Lenient, VARIANT, VARIANT_FIELDS, lenient};
