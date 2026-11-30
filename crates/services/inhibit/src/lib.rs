//! The idle service: whether the user has been idle, and who keeps the session from idling. It
//! backs the `Idle` global of the `@atria` library.
//!
//! [`Inhibit`] is an actor on atria-core's runtime and publishes one [`InhibitState`]. It reads
//! the compositor's idle notifications (`ext-idle-notify-v1`) on a connection of its own, serves
//! `org.freedesktop.ScreenSaver` on the session bus while a window places
//! [`IdleInhibitorServer`] (zbus on the services runtime), and reads logind's `BlockInhibited` and
//! its session's `LockedHint` on the system bus; all addresses are given at construction
//! ([`Backends`]). D-Bus and Wayland types stay private. [`IdleView`] is what the global shows,
//! and `ui/idle.slint` is generated from it.
//!
//! # Notes
//!
//! - **One answer:** `idle-for` is true only while nothing inhibits. Programs that use the
//!   Wayland `idle-inhibit` protocol are honoured by the compositor already: its idle
//!   notifications never fire during one. The others (`org.freedesktop.ScreenSaver`, logind's
//!   idle blocks) are the service's `inhibitors`, which it holds `idle-for` false for.
//! - **Why a server:** browsers and players ask `org.freedesktop.ScreenSaver.Inhibit` not to idle
//!   while a video plays; sway serves nothing there, and swayidle doesn't listen on it. Like every
//!   bus role, the name is served only where a config places [`IdleInhibitorServer`] in a `Logic`
//!   window.
//! - **Served:** `Inhibit(application, reason) -> cookie`, `UnInhibit(cookie)` and `GetActive`
//!   at `/org/freedesktop/ScreenSaver` and `/ScreenSaver`, and the `ActiveChanged(bool)` signal on
//!   both. `Lock`, `SimulateUserActivity`, `GetActiveTime` and `SetActive` aren't served. The name
//!   is owned for as long as the element is placed, with no window reading anything: a client
//!   that calls `Inhibit` while the name is free gets an error and doesn't retry, and the
//!   cookies of the clients that hold one must outlive a window that comes and goes. When the
//!   element goes, what clients hold is forgotten: they can't end it any more.
//! - **Locked:** `GetActive` answers this user's session's `LockedHint`, which the lock service
//!   sets while the session is locked, and `ActiveChanged` follows every change of it (`KeePassXC`
//!   locks its databases with the session on it; Chromium's idle API reads `GetActive`). The two
//!   services don't know each other: logind is the channel. Without logind, or without a session
//!   of this process, `GetActive` is false. The hint is followed while the name is served,
//!   whether or not a window reads anything: its readers are other programs, and a change is one
//!   signal.
//! - **Cookies:** a `u32`, never 0, one per `Inhibit` call. Only the sender that called `Inhibit`
//!   may `UnInhibit` it; another sender's cookie, or one that doesn't exist, is an `InvalidArgs`
//!   error. An inhibitor also ends when its sender leaves the bus (a crashed player), found by
//!   following `NameOwnerChanged` for the sender's unique name while it holds any. What clients
//!   hold survives a restart of the run, on the bus it was made on: the id of the session bus is
//!   kept with it, and a different bus, which hands out the same unique names to others, starts
//!   with nothing held.
//! - **Calls are answered one at a time** (`spawn = false`), so an `UnInhibit` can't overtake its
//!   `Inhibit`. The actor follows the senders' names over a second connection: a client that sends
//!   many calls at once fills zbus's queue for the object server, and the serving connection's
//!   reader then reads no replies.
//! - **Caps:** 256 inhibitors at once and 32 per sender (`Inhibit` fails with `LimitsExceeded`
//!   over either), and `application` and `reason` are cut to 200 characters on one line.
//! - **The name:** requested without replacing and without queueing. When another program owns it
//!   (a desktop's own screensaver service) the service stays available with `serving: false`, the
//!   log says who owns it, and logind's locks still count; the name is requested again when that
//!   owner leaves, which the bus says (`NameOwnerChanged`) whether or not a window reads anything.
//! - **logind:** while a counting window reads `inhibited` or `inhibitors`, or asks `idle-for`,
//!   `BlockInhibited` of the manager is followed; while it includes `idle`, `ListInhibitors`
//!   names the holders whose mode is `block` and whose `what` includes `idle`, and the rows are
//!   those held by this user's account (`Backends::uid`), by root or by a system service (a user
//!   id below 1000), at most 256, their `who` and `why` cut and made one line like the clients'
//!   text; one row `logind` stands for them when the list names no holder at all. Another
//!   account's lock makes no row: systemd lets any local account take an idle block, and it would
//!   keep this session from locking. Without a reader the connection to logind's manager is
//!   dropped and the rows are empty. logind missing or failing at a read leaves the service
//!   without its locks until the next read of the inhibitors; it isn't an error.
//! - **The compositor:** one `ext_idle_notification_v1` per timeout asked about, made with
//!   `get_idle_notification`; a timeout of 0 is ignored. The connection reads the registry from
//!   the start, so `available` is known; the notifier and the seat are bound while a timeout is
//!   asked about. The compositor counts from the seat's last input.
//! - **What it doesn't do:** the shell has no idle actions of its own: a config holds its own
//!   while `idle-for` is true.

mod error;
mod held;
mod logind;
mod notify;
mod server;
mod service;
mod state;

pub use error::Error;
pub use service::{Backends, Inhibit, InhibitConfig};
pub use state::{
    IdleFor, IdleInhibitorServer, IdleView, InhibitState, Inhibitor, InhibitorSource,
};
