//! What the `Clock` global declares: the time, and the functions a binding calls to write and
//! compute dates, which the UI thread answers at once.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use atria_core::definition::{
    Context, Function, FunctionOver, Project, PropertyId, Query, Shape, View,
};
use chrono::Locale;
use jiff::tz::TimeZone;

use crate::locale;
use crate::time::{date, days_in_month, format, month_grid, parts, zone_named};

/// The time at the last tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockState {
    /// Seconds since the Unix epoch.
    pub now: i64,
}

impl Default for ClockState {
    /// [`current`](Self::current), so the state is right before the service has run.
    fn default() -> Self {
        Self::current()
    }
}

impl ClockState {
    /// The state for the wall clock's current second.
    #[must_use]
    pub fn current() -> Self {
        Self {
            now: jiff::Timestamp::now().as_second(),
        }
    }
}

/// A time broken into calendar fields, in the local time zone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Shape)]
pub struct ClockParts {
    /// The year, such as 2026.
    pub year: i32,
    /// The month, 1 (January) to 12.
    pub month: i32,
    /// The day of the month, from 1.
    pub day: i32,
    /// The day of the week, 1 (Monday) to 7 (Sunday), as ISO 8601 counts.
    pub weekday: i32,
    /// The hour, 0 to 23.
    pub hour: i32,
    /// The minute, 0 to 59.
    pub minute: i32,
    /// The second, 0 to 59.
    pub second: i32,
}

/// The time now, and functions to write and compute dates in the local time zone.
///
/// It wakes the shell only as often as a window shows it: on the minute, or every second while a
/// binding asks `now-every(1s)`, or each second until an end `remaining` is asked about.
#[derive(Debug, PartialEq, View)]
#[view(global = "Clock", context = ClockContext)]
pub struct ClockView {
    /// Seconds since the Unix epoch, a whole number of them, as of the last tick. Ticks fall on
    /// whole multiples of the interval on the wall clock.
    #[view(rate = "60s")]
    pub now: f64,
    /// The first day of the week in the locale of the shell's environment (`LC_ALL`,
    /// `LC_TIME`, `LANG`), numbered like `parts`' `weekday`: 1 (Monday) to 7 (Sunday). It is
    /// 7 for `en_US`, 1 for `de_DE`, and 1 for `C`, `POSIX` and a locale the shell doesn't know.
    /// Read once at start.
    pub first_weekday: i32,
}

impl Default for ClockView {
    /// The wall clock's time, so the first frame is right before the first state.
    fn default() -> Self {
        Self::project(&ClockState::current(), &ClockContext::default())
    }
}

impl Project<ClockState> for ClockView {
    fn project(state: &ClockState, context: &ClockContext) -> Self {
        Self {
            now: seconds(state.now),
            first_weekday: context.first_weekday,
        }
    }
}

/// `time` (seconds since the Unix epoch, like `now`) in the local time zone, written with a
/// strftime pattern: `%H:%M`, `%a, %d.%m, %H:%M`, `%A, %-d. %B %Y`, `%V` for the ISO week.
///
/// The names of days and months (`%a %A %b %B`, `%p`) and the formats `%x %X %c %r` follow the
/// locale of the shell's environment (`LC_ALL`, `LC_TIME`, `LANG`), read once at start; `C`,
/// `POSIX` and a locale the shell doesn't know give English. `%^a` (and `%^B`, `%^p`, …) write
/// the name in capitals. The directives take `-`, `_` and `0` as padding flags and no width: a
/// pattern with a width such as `%5a` or `%3d`, or one that doesn't parse, comes back as it is. A
/// `time` out of range gives an empty text.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Format {
    /// Seconds since the Unix epoch, such as `Clock.now`.
    pub time: f64,
    /// The strftime pattern.
    pub pattern: String,
}

/// `time` (seconds since the Unix epoch, like `now`) as numbers in the local time zone, where
/// a calendar or a clock face computes with them instead of parsing `format`'s text. A `time`
/// that isn't a finite number, or is out of range, gives all zeros. Names of months and days
/// are `format`'s: `parts` has only numbers.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ClockParts)]
pub struct Parts {
    /// Seconds since the Unix epoch, such as `Clock.now`.
    pub time: f64,
}

/// `format` in the time zone `zone`, an IANA name from the system's zoneinfo (`UTC`,
/// `Europe/Berlin`, `America/New_York`); a name the system doesn't know (logged) counts as
/// `UTC`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct FormatIn {
    /// Seconds since the Unix epoch, such as `Clock.now`.
    pub time: f64,
    /// The IANA zone name.
    pub zone: String,
    /// The strftime pattern.
    pub pattern: String,
}

/// The start of a day in the local time zone, in seconds since the Unix epoch; 0 for a date out
/// of range.
///
/// A month outside 1 to 12 counts on into the next or back into the previous year, as calendars
/// paging through months need, and a day outside the month the same way: 0 is the last day of the
/// previous month, 32 of January is 1 February. `date(y, m, d + 7)` is a week on, which needs no
/// `+ 43200` against daylight saving.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = f64)]
pub struct Date {
    /// The year.
    pub year: i32,
    /// The month, 1 to 12.
    pub month: i32,
    /// The day of the month.
    pub day: i32,
}

/// How many days a month has, 0 for one out of range; months outside 1 to 12 count as for `date`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = i64)]
pub struct DaysInMonth {
    /// The year.
    pub year: i32,
    /// The month, 1 to 12.
    pub month: i32,
}

/// A day of a month view, in the local time zone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Shape)]
pub struct ClockDay {
    /// The start of the day, in seconds since the Unix epoch, as `date` gives it.
    pub date: f64,
    /// The day of the month, from 1.
    pub day: i32,
    /// The day of the week, 1 (Monday) to 7 (Sunday), as ISO 8601 counts.
    pub weekday: i32,
    /// Whether the day is in the month the view shows, not in a week it borrows from the
    /// neighbouring months.
    pub in_month: bool,
    /// Whether `now` is in the day.
    pub today: bool,
}

/// The 42 days (six weeks) of a month view in calendar order, from the week that holds the 1st,
/// which starts on `first-weekday` (1 Monday to 7 Sunday like `Clock.first-weekday`; outside it,
/// the nearest). A month outside 1 to 12 counts on into the next or back into the previous year,
/// as for `date`; a year out of range gives an empty list.
///
/// `today` turns at midnight, which the minute tick of `now` finds; the list keeps its rows
/// otherwise, so a `for` over it is not rebuilt.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Vec<ClockDay>)]
pub struct MonthGrid {
    /// The year.
    pub year: i32,
    /// The month, 1 to 12.
    pub month: i32,
    /// The weekday the weeks start on.
    pub first_weekday: i32,
}

/// The time left until `end`, a moment in seconds since the Unix epoch like `now`, rounded up to
/// whole seconds and never below 0: `Strings.duration(Clock.remaining(Lock.retry-end))` counts
/// down.
///
/// While a counting window asks, the service answers on each second boundary relative to `end`,
/// once more with 0 at `end`, and then no more. Every ask shares one timer.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = Duration)]
pub struct Remaining {
    /// The moment the wait ends, such as `Lock.retry-end`.
    pub end: f64,
}

/// What the clock's functions share on the UI thread: the locale of the day and month names,
/// read from the environment once, and the zones `format-in` found by name, each looked up once
/// since bindings ask at every evaluation. The local zone isn't kept: jiff caches it.
#[derive(Debug)]
pub struct ClockContext {
    named: RefCell<HashMap<String, TimeZone>>,
    locale: Locale,
    first_weekday: i32,
}

impl Default for ClockContext {
    fn default() -> Self {
        Self::new(locale::from_environment())
    }
}

impl Context for ClockContext {}

impl ClockContext {
    pub(crate) fn new(locale: Locale) -> Self {
        Self {
            named: RefCell::default(),
            locale,
            first_weekday: locale::first_weekday(locale),
        }
    }

    fn zone(&self, name: &str) -> TimeZone {
        if let Some(zone) = self.named.borrow().get(name) {
            return zone.clone();
        }
        let zone = zone_named(name);
        self.named
            .borrow_mut()
            .insert(name.to_owned(), zone.clone());
        zone
    }
}

impl Function<ClockContext> for Format {
    fn answer(&self, clock: &ClockContext) -> String {
        format(
            &TimeZone::system(),
            whole_seconds(self.time),
            &self.pattern,
            clock.locale,
        )
    }
}

impl Function for Parts {
    fn answer(&self, (): &()) -> ClockParts {
        if !self.time.is_finite() {
            return ClockParts::default();
        }
        parts(&TimeZone::system(), whole_seconds(self.time))
    }
}

impl Function<ClockContext> for FormatIn {
    fn answer(&self, clock: &ClockContext) -> String {
        format(
            &clock.zone(&self.zone),
            whole_seconds(self.time),
            &self.pattern,
            clock.locale,
        )
    }
}

impl Function for Date {
    fn answer(&self, (): &()) -> f64 {
        seconds(date(
            &TimeZone::system(),
            self.year.into(),
            self.month.into(),
            self.day.into(),
        ))
    }
}

impl FunctionOver<ClockState> for MonthGrid {
    const READS: &'static [PropertyId] = &[ClockView::NOW];

    fn answer_over(&self, state: &ClockState, (): &()) -> Vec<ClockDay> {
        month_grid(
            &TimeZone::system(),
            state.now,
            self.year.into(),
            self.month.into(),
            self.first_weekday.into(),
        )
    }
}

impl Function for DaysInMonth {
    fn answer(&self, (): &()) -> i64 {
        days_in_month(self.year.into(), self.month.into())
    }
}

/// The whole seconds of an instant, rounded down; 0 for NaN, and a time out of range saturates,
/// which the formatter then refuses.
fn whole_seconds(time: f64) -> i64 {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a float to int `as` saturates and maps NaN to 0, which is what an instant out of range needs"
    )]
    {
        time.floor() as i64
    }
}

/// Seconds since the epoch as the library's `float`.
fn seconds(count: i64) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "seconds stay far below 2^53")]
    {
        count as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 14:05:30 UTC on Sunday, 8 November 2026.
    const SUNDAY: f64 = 1_794_146_730.0;

    #[test]
    fn the_functions_answer_in_the_local_and_in_named_zones() {
        let clock = ClockContext::new(Locale::POSIX);
        let format_in = |zone: &str| FormatIn {
            time: SUNDAY,
            zone: zone.into(),
            pattern: "%H:%M".into(),
        };
        assert_eq!(format_in("UTC").answer(&clock), "14:05");
        assert_eq!(
            DaysInMonth {
                year: 2024,
                month: 2
            }
            .answer(&()),
            29
        );
        let new_year = Date {
            year: 2026,
            month: 1,
            day: 1,
        };
        assert!(new_year.answer(&()) > 0.0);
        let year = Format {
            time: SUNDAY,
            pattern: "%Y".into(),
        };
        assert_eq!(year.answer(&clock).len(), 4);
        for time in [f64::NAN, f64::INFINITY] {
            assert_eq!(Parts { time }.answer(&()), ClockParts::default());
        }
        assert!(Parts { time: SUNDAY }.answer(&()).year >= 2026);
    }

    #[test]
    fn format_in_writes_the_names_of_the_locale_and_keeps_the_zones_it_found() {
        let clock = ClockContext::new(Locale::de_DE);
        let written = FormatIn {
            time: SUNDAY,
            zone: "Europe/Berlin".into(),
            pattern: "%A, %-d. %B %Y".into(),
        };
        assert_eq!(written.answer(&clock), "Sonntag, 8. November 2026");
        assert_eq!(written.answer(&clock), "Sonntag, 8. November 2026");
        assert_eq!(clock.named.borrow().len(), 1, "looked up once");
    }

    #[test]
    fn the_view_shows_the_first_weekday_of_the_locale() {
        let first = |locale| {
            ClockView::project(&ClockState { now: 0 }, &ClockContext::new(locale)).first_weekday
        };
        assert_eq!(first(Locale::en_US), 7);
        assert_eq!(first(Locale::de_DE), 1);
        assert_eq!(first(Locale::POSIX), 1);
    }

    #[test]
    fn before_a_state_the_view_shows_the_current_time() {
        let now = seconds(ClockState::current().now);
        assert!((ClockView::default().now - now).abs() <= 2.0);
        assert_eq!(
            ClockView::project(&ClockState { now: 7 }, &ClockContext::default()).now,
            7.0
        );
        assert_eq!(whole_seconds(7.9), 7);
        assert_eq!(whole_seconds(f64::NAN), 0);
    }
}
