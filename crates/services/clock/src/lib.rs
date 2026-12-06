//! The time, as the `Clock` global of the `@atria` library.
//!
//! [`Clock`] publishes `now` as often as a counting window reads it: on the minute, or at the
//! interval a binding asks with `now-every`; with no reader there is no timer. `remaining` ticks
//! on the second boundary of each end it is asked about, and only until that end. The state is the
//! current time before the first tick, and so is the view before the first state, so the first
//! frame has one. The date functions answer on the UI thread from their arguments, in the local
//! time zone.
//!
//! # Notes
//!
//! - **Zones:** `Clock.format-in` finds a zone by name through jiff in the system's zoneinfo
//!   (`TZDIR`, else the usual directories), with no bundled database, and caches the zones it
//!   found. An unknown name is UTC, logged. The flake's test check sets `TZDIR` to tzdata, as its
//!   sandbox has none.
//! - **Names:** `Clock.format` and `format-in` write the names of days and months, `%p`, and the
//!   formats `%x %X %c %r` in the locale of the environment (`LC_ALL`, `LC_TIME`, `LANG`, the
//!   first that isn't empty), read once when the global's functions get their [`ClockContext`]. The
//!   tables are glibc's, compiled in through chrono's `unstable-locales`: no process, no file. `C`,
//!   `POSIX` and a locale without tables give English. Zones, `parts` and the date functions stay
//!   jiff's; `%Z` is jiff's abbreviation.
//! - **Local zone:** the date functions and `format` ask jiff for the system's zone each time;
//!   jiff caches it for five minutes, so a changed time zone shows within that.

mod locale;
mod service;
mod time;
mod view;

pub use service::Clock;
pub use view::{
    ClockContext, ClockDay, ClockParts, ClockState, ClockView, Date, DaysInMonth, Format, FormatIn,
    MonthGrid, Parts, Remaining,
};
