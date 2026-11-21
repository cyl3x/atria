//! The `Clock` global of the `@atria` library: the time, published by the [`Clock`] service
//! exactly as often as a counting window reads it (on the minute, or at the interval a binding
//! asks with `now-every`), and date functions in the local time zone, which the UI thread answers
//! at once.
//!
//! # Notes
//!
//! - **Zones:** `Clock.format-in` finds a zone by name through jiff in the system's zoneinfo
//!   (`TZDIR`, else the usual directories), with no bundled database, and caches the zones it
//!   found. An unknown name is UTC, logged. The flake's test check sets `TZDIR` to tzdata, as its
//!   sandbox has none.
//! - **Names:** `Clock.format` and `format-in` write the names of days and months, `%p`, and the
//!   formats `%x %X %c %r` in the locale of the environment (`LC_ALL`, `LC_TIME`, `LANG`, the
//!   first that isn't empty), read once when the global's functions get their [`ClockContext`],
//!   with no process and no file: chrono's `unstable-locales` has glibc's tables compiled in
//!   (through `pure-rust-locales`). A locale it doesn't have, `C` and `POSIX` are English. Zones,
//!   `parts` and the date functions stay jiff's; `%Z` is jiff's abbreviation.
//! - **Local zone:** the date functions and `format` ask jiff for the system's zone each time;
//!   jiff caches it for five minutes, so a changed time zone shows within that.
//! - **Ticks:** `now` is rate-driven: a plain read ticks at every full minute, and
//!   `Clock.now-every(1s)` at every full second while a binding asks it; without a reader there
//!   is no timer. The runtime's timer ends at the wall-clock moment even if the machine was
//!   suspended in between, so the first read after a resume is right. The state is the current
//!   time before the first tick, and so is the view before the first state, so the first frame
//!   has one.
//! - **Functions:** `format`, `parts`, `format-in`, `date` and `days-in-month` are answered on
//!   the UI thread from their arguments, in the call: never pending, and the actor isn't asked.

mod locale;
mod service;
mod time;
mod view;

pub use service::Clock;
pub use view::{
    ClockContext, ClockParts, ClockState, ClockView, Date, DaysInMonth, Format, FormatIn, Parts,
};
