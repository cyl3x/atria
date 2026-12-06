//! Time arithmetic and formatting in a zone, over plain values.

use std::borrow::Cow;
use std::fmt::{self, Write as _};

use chrono::format::{Item, StrftimeItems};
use chrono::{DateTime, FixedOffset, LocalResult, Locale, NaiveDate, NaiveDateTime, Offset};
use jiff::{Span, Timestamp, civil::Date, tz::TimeZone};

use crate::view::{ClockDay, ClockParts};

/// `time` in `zone` written with `pattern`, its day and month names (and `%x %X %c %r`) in
/// `locale`; the pattern itself when it doesn't parse, and nothing for a time out of range.
///
/// Zones are jiff's, the strftime is chrono's, which has the locales' names. It lacks some of
/// jiff's directives, which are rewritten first ([`rewrite`]): `%^a`-style uppercase names, `%Z`
/// with a flag, and `%N`. A width such as `%5a` is an error in chrono, so the pattern comes back.
pub(crate) fn format(zone: &TimeZone, time: i64, pattern: &str, locale: Locale) -> String {
    let Ok(timestamp) = Timestamp::from_second(time) else {
        return String::new();
    };
    let info = zone.to_offset_info(timestamp);
    let Some(at) = chrono_time(time, info.offset().seconds(), info.abbreviation()) else {
        return String::new();
    };
    let written = rewrite(pattern, |directive, flags| {
        let upper = flags.contains('^');
        match directive {
            'Z' if flags.contains('#') => Some(escaped(&info.abbreviation().to_lowercase())),
            'Z' if upper => Some(escaped(&info.abbreviation().to_uppercase())),
            'Z' if !flags.is_empty() => Some(escaped(info.abbreviation())),
            'N' if flags.is_empty() => Some("%9f".to_owned()),
            'a' | 'A' | 'b' | 'B' | 'h' | 'p' | 'P' if upper => {
                let mut name = String::new();
                write!(
                    name,
                    "{}",
                    at.format_localized(&format!("%{directive}"), locale)
                )
                .ok()?;
                Some(escaped(&name.to_uppercase()))
            }
            _ => None,
        }
    });
    let items = StrftimeItems::new_with_locale(&written, locale);
    if items.clone().any(|item| matches!(item, Item::Error)) {
        tracing::warn!(pattern, "a time pattern that doesn't parse");
        return pattern.to_owned();
    }
    let mut text = String::new();
    // a pattern checked above can still fail to write for a field the time lacks
    if let Err(error) = write!(text, "{}", at.format_localized_with_items(items, locale)) {
        tracing::warn!(pattern, %error, "a time pattern that can't be written");
        return pattern.to_owned();
    }
    text
}

/// A zone of one offset that chrono's `%Z` writes as `name`: chrono writes the name of a zone as
/// its offset's `Display`, which for a `FixedOffset` is the number, where jiff knows `CET`.
#[derive(Debug, Clone, Copy)]
struct Named<'a> {
    offset: FixedOffset,
    name: &'a str,
}

impl fmt::Display for Named<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

impl Offset for Named<'_> {
    fn fix(&self) -> FixedOffset {
        self.offset
    }
}

impl chrono::TimeZone for Named<'_> {
    type Offset = Self;

    fn from_offset(offset: &Self) -> Self {
        *offset
    }

    fn offset_from_local_date(&self, _local: &NaiveDate) -> LocalResult<Self> {
        LocalResult::Single(*self)
    }

    fn offset_from_local_datetime(&self, _local: &NaiveDateTime) -> LocalResult<Self> {
        LocalResult::Single(*self)
    }

    fn offset_from_utc_date(&self, _utc: &NaiveDate) -> Self {
        *self
    }

    fn offset_from_utc_datetime(&self, _utc: &NaiveDateTime) -> Self {
        *self
    }
}

/// The instant `time` seen at `offset` seconds east of UTC, in a zone called `name`; `None` out of
/// chrono's range.
fn chrono_time(time: i64, offset: i32, name: &str) -> Option<DateTime<Named<'_>>> {
    let offset = FixedOffset::east_opt(offset)?;
    Some(DateTime::from_timestamp(time, 0)?.with_timezone(&Named { offset, name }))
}

/// `text` as literal text of a pattern: its `%` doubled.
fn escaped(text: &str) -> String {
    text.replace('%', "%%")
}

/// `pattern` with each directive `replacement` answers for (given the directive's letter and its
/// flags and width, such as `^`) replaced by that text, which is pattern text; the pattern itself,
/// not copied, when nothing is replaced. `%%` is skipped.
fn rewrite(pattern: &str, replacement: impl Fn(char, &str) -> Option<String>) -> Cow<'_, str> {
    let mut out: Option<String> = None;
    let mut copied = 0;
    let mut at = 0;
    while let Some(found) = pattern.get(at..).and_then(|rest| rest.find('%')) {
        let start = at + found;
        let after = pattern.get(start + 1..).unwrap_or_default();
        let flags = after
            .find(|c: char| !matches!(c, '_' | '-' | '^' | '#' | '0'..='9'))
            .unwrap_or(after.len());
        let Some(directive) = after.get(flags..).and_then(|rest| rest.chars().next()) else {
            break;
        };
        at = start + 1 + flags + directive.len_utf8();
        let Some(text) = replacement(directive, after.get(..flags).unwrap_or_default()) else {
            continue;
        };
        let out = out.get_or_insert_with(String::new);
        out.push_str(pattern.get(copied..start).unwrap_or_default());
        out.push_str(&text);
        copied = at;
    }
    match out {
        Some(mut out) => {
            out.push_str(pattern.get(copied..).unwrap_or_default());
            Cow::Owned(out)
        }
        None => Cow::Borrowed(pattern),
    }
}

/// The calendar fields of `time` in `zone`; all zeros for a time out of range.
pub(crate) fn parts(zone: &TimeZone, time: i64) -> ClockParts {
    let Ok(timestamp) = Timestamp::from_second(time) else {
        return ClockParts::default();
    };
    let at = timestamp.to_zoned(zone.clone());
    ClockParts {
        year: at.year().into(),
        month: at.month().into(),
        day: at.day().into(),
        weekday: at.weekday().to_monday_one_offset().into(),
        hour: at.hour().into(),
        minute: at.minute().into(),
        second: at.second().into(),
    }
}

/// The zone the IANA name `name` (`Europe/Berlin`, `UTC`) names, from the system's zoneinfo; UTC,
/// logged, when the system doesn't know it.
pub(crate) fn zone_named(name: &str) -> TimeZone {
    TimeZone::get(name).unwrap_or_else(|error| {
        tracing::warn!(zone = name, %error, "a time zone the system doesn't know, UTC used");
        TimeZone::UTC
    })
}

/// The month `month` of `year`, counted on into the next or back into the previous year.
fn month_of(year: i64, month: i64) -> Option<(i16, i8)> {
    let zero_based = month.checked_sub(1)?;
    let year = year.checked_add(zero_based.div_euclid(12))?;
    let month = zero_based.rem_euclid(12) + 1;
    Some((i16::try_from(year).ok()?, i8::try_from(month).ok()?))
}

/// The start of the day in `zone`, in seconds since the epoch; 0 for a date out of range. A day
/// outside the month counts on into the next months or back into the previous ones.
pub(crate) fn date(zone: &TimeZone, year: i64, month: i64, day: i64) -> i64 {
    let Some((year, month)) = month_of(year, month) else {
        return 0;
    };
    let Some(days) = day
        .checked_sub(1)
        .and_then(|days| Span::new().try_days(days).ok())
    else {
        return 0;
    };
    Date::new(year, month, 1)
        .and_then(|first| first.checked_add(days))
        .and_then(|date| date.to_zoned(zone.clone()))
        .map_or(0, |zoned| zoned.timestamp().as_second())
}

/// How many days the month has; 0 for one out of range.
pub(crate) fn days_in_month(year: i64, month: i64) -> i64 {
    month_of(year, month)
        .and_then(|(year, month)| Date::new(year, month, 1).ok())
        .map_or(0, |date| date.days_in_month().into())
}

/// The six weeks of a month view in `zone`, from the week that holds the 1st, which starts on
/// `first_weekday` (1 Monday to 7 Sunday, clamped); empty for a month out of range. `today` is
/// the day `now` falls on.
pub(crate) fn month_grid(
    zone: &TimeZone,
    now: i64,
    year: i64,
    month: i64,
    first_weekday: i64,
) -> Vec<ClockDay> {
    let Some((year, month)) = month_of(year, month) else {
        return Vec::new();
    };
    let today = Timestamp::from_second(now)
        .ok()
        .map(|now| now.to_zoned(zone.clone()).date());
    let first_weekday = first_weekday.clamp(1, 7);
    let grid = Date::new(year, month, 1).ok().and_then(|first| {
        let lead =
            (i64::from(first.weekday().to_monday_one_offset()) - first_weekday).rem_euclid(7);
        let start = first.checked_sub(Span::new().try_days(lead).ok()?).ok()?;
        (0..42_i64)
            .map(|index| {
                let day = start.checked_add(Span::new().try_days(index).ok()?).ok()?;
                let begins = day.to_zoned(zone.clone()).ok()?.timestamp().as_second();
                #[expect(clippy::cast_precision_loss, reason = "seconds stay far below 2^53")]
                let date = begins as f64;
                Some(ClockDay {
                    date,
                    day: day.day().into(),
                    weekday: day.weekday().to_monday_one_offset().into(),
                    in_month: day.year() == year && day.month() == month,
                    today: Some(day) == today,
                })
            })
            .collect::<Option<Vec<_>>>()
    });
    grid.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use jiff::tz::{self, TimeZone};
    use std::assert_matches;

    use super::*;

    /// 14:05:30 UTC on Sunday, 8 November 2026.
    const SUNDAY: i64 = 1_794_146_730;

    fn english(zone: &TimeZone, time: i64, pattern: &str) -> String {
        format(zone, time, pattern, Locale::POSIX)
    }

    fn german(zone: &TimeZone, time: i64, pattern: &str) -> String {
        format(zone, time, pattern, Locale::de_DE)
    }

    fn berlin_summer() -> TimeZone {
        TimeZone::fixed(tz::offset(2))
    }

    #[test]
    fn times_are_written_in_the_zone() {
        // 14:05:30 UTC on 8 November 2026
        let time = 1_794_146_730;
        assert_eq!(english(&TimeZone::UTC, time, "%H:%M"), "14:05");
        assert_eq!(
            english(&berlin_summer(), time, "%a, %d.%m, %H:%M"),
            "Sun, 08.11, 16:05"
        );
        assert_eq!(english(&TimeZone::UTC, time, "%V"), "45");
        assert_eq!(english(&TimeZone::UTC, time, "%H:%"), "%H:%");
    }

    #[test]
    fn parts_follow_the_zone_across_a_dst_change_and_a_year_boundary() {
        let berlin = zone_named("Europe/Berlin");
        let at = |zone: &TimeZone, time| {
            let p = parts(zone, time);
            (
                p.year, p.month, p.day, p.weekday, p.hour, p.minute, p.second,
            )
        };
        // 00:59:59 UTC on 29 March 2026 is 01:59:59 in Berlin; a second later it is 03:00:00 (the
        // clocks skip an hour)
        assert_eq!(at(&berlin, 1_774_745_999), (2026, 3, 29, 7, 1, 59, 59));
        assert_eq!(at(&berlin, 1_774_746_000), (2026, 3, 29, 7, 3, 0, 0));
        // 00:59:59 UTC on 25 October 2026 is 02:59:59 in summer time; a second later the clocks go
        // back to 02:00:00
        assert_eq!(at(&berlin, 1_792_889_999), (2026, 10, 25, 7, 2, 59, 59));
        assert_eq!(at(&berlin, 1_792_890_000), (2026, 10, 25, 7, 2, 0, 0));
        // 23:00:00 UTC on 31 December 2025 is already midnight on 1 January 2026 in Berlin, a
        // Thursday; in UTC still the 31st, a Wednesday
        assert_eq!(at(&berlin, 1_767_222_000), (2026, 1, 1, 4, 0, 0, 0));
        assert_eq!(
            at(&TimeZone::UTC, 1_767_222_000),
            (2025, 12, 31, 3, 23, 0, 0)
        );
        assert_eq!(at(&TimeZone::UTC, i64::MAX), (0, 0, 0, 0, 0, 0, 0));
    }

    #[test]
    fn zones_come_from_the_system_and_fall_back_to_utc() {
        // 14:05:30 UTC on 8 November 2026: Berlin is on winter time (+1), New York on standard (-5)
        let time = 1_794_146_730;
        assert_eq!(english(&zone_named("UTC"), time, "%H:%M"), "14:05");
        assert_eq!(
            english(&zone_named("Europe/Berlin"), time, "%H:%M"),
            "15:05"
        );
        assert_eq!(
            english(&zone_named("America/New_York"), time, "%H:%M"),
            "09:05"
        );
        assert_eq!(english(&zone_named("No/Such_Zone"), time, "%H:%M"), "14:05");
        assert_eq!(english(&zone_named(""), time, "%H:%M"), "14:05");
    }

    #[test]
    fn dates_count_months_across_years() {
        assert_eq!(date(&TimeZone::UTC, 2026, 1, 1), 1_767_225_600);
        assert_eq!(
            date(&TimeZone::UTC, 2025, 13, 1),
            date(&TimeZone::UTC, 2026, 1, 1)
        );
        assert_eq!(
            date(&TimeZone::UTC, 2026, 0, 1),
            date(&TimeZone::UTC, 2025, 12, 1)
        );
        assert_eq!(date(&berlin_summer(), 2026, 1, 1), 1_767_225_600 - 7_200);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 14), 28);
        assert_eq!(days_in_month(i64::MAX, 1), 0);
    }

    #[test]
    fn dates_count_days_across_months() {
        let utc = &TimeZone::UTC;
        assert_eq!(date(utc, 2026, 1, 0), date(utc, 2025, 12, 31));
        assert_eq!(date(utc, 2026, 1, 32), date(utc, 2026, 2, 1));
        assert_eq!(date(utc, 2026, 2, 29), date(utc, 2026, 3, 1));
        assert_eq!(date(utc, 2026, 3, -1), date(utc, 2026, 2, 27));
        assert_eq!(date(utc, 2026, 1, 1 + 400), date(utc, 2027, 2, 5));
        assert_eq!(date(utc, 2026, 1, i64::MAX), 0);
        assert_eq!(date(utc, 2026, 1, i64::MIN), 0);
    }

    #[test]
    fn a_day_steps_over_a_daylight_saving_change() {
        // Berlin: 29 March 2026 has 23 hours
        let berlin = &zone_named("Europe/Berlin");
        assert_eq!(date(berlin, 2026, 2, 57), 1_774_738_800);
        assert_eq!(date(berlin, 2026, 2, 58), 1_774_821_600);
    }

    #[test]
    fn german_names_and_formats_follow_the_locale() {
        let utc = &TimeZone::UTC;
        assert_eq!(german(utc, SUNDAY, "%a %A"), "So Sonntag");
        assert_eq!(german(utc, SUNDAY, "%b %B"), "Nov November");
        assert_eq!(german(utc, SUNDAY, "%^a %^B"), "SO NOVEMBER");
        assert_eq!(german(utc, SUNDAY, "%x"), "08.11.2026");
        assert_eq!(german(utc, SUNDAY, "%X"), "14:05:30");
        assert_eq!(german(utc, SUNDAY, "%c"), "So 08 Nov 2026 14:05:30 UTC");
        assert_eq!(german(utc, SUNDAY, "100%% %-d. %B"), "100% 8. November");
        // de_DE has no AM or PM: chrono writes nothing
        assert_eq!(german(utc, SUNDAY, "%p"), "");
        assert_eq!(english(utc, SUNDAY, "%p"), "PM");
        assert_eq!(format(utc, SUNDAY, "%a %B", Locale::fr_FR), "dim. novembre");
    }

    #[test]
    fn the_zone_name_is_the_abbreviation_and_not_an_offset() {
        let berlin = zone_named("Europe/Berlin");
        assert_eq!(german(&berlin, SUNDAY, "%H:%M %Z"), "15:05 CET");
        assert_eq!(german(&berlin, SUNDAY, "%^Z|%#Z|%-Z"), "CET|cet|CET");
        assert_eq!(german(&berlin, SUNDAY, "%%Z %Z"), "%Z CET");
        assert_eq!(german(&TimeZone::UTC, SUNDAY, "%Z"), "UTC");
        assert_eq!(german(&berlin, SUNDAY, "%z %:z"), "+0100 +01:00");
    }

    #[test]
    fn a_pattern_that_doesnt_parse_is_returned_as_it_is() {
        for pattern in ["%H:%", "%Q", "%E", "%!"] {
            assert_eq!(german(&TimeZone::UTC, SUNDAY, pattern), pattern);
        }
    }

    #[test]
    fn a_pattern_nothing_rewrites_is_not_copied() {
        let zone = |directive, _flags: &str| (directive == 'Z').then(|| "CET".to_owned());
        assert_matches!(rewrite("%H:%M %% %-d", zone), Cow::Borrowed(_));
        assert_eq!(rewrite("a%Zb%5Zc%%Z", zone), "aCETbCETc%%Z");
    }

    #[test]
    fn a_width_is_chronos_error_and_the_pattern_comes_back() {
        for pattern in ["%5a", "%3d"] {
            assert_eq!(english(&TimeZone::UTC, SUNDAY, pattern), pattern);
        }
    }

    /// Every directive the docs, the guide, `examples/` and `tests/` use, and more, written in
    /// English by chrono, which `format` uses, as jiff writes them.
    #[test]
    fn english_matches_what_jiff_wrote_for_the_directives_in_use() {
        let zones = [TimeZone::UTC, zone_named("Europe/Berlin"), berlin_summer()];
        let patterns = [
            "%H:%M",
            "%H:%M:%S",
            "%a, %d.%m, %H:%M",
            "%A, %-d. %B %Y",
            "%a",
            "%A",
            "%b",
            "%B",
            "%d",
            "%m",
            "%Y",
            "%y",
            "%S",
            "%V",
            "%U",
            "%u",
            "%s",
            "%-d",
            "%e",
            "%k",
            "%l",
            "%-H",
            "%G",
            "%j",
            "%I",
            "%p",
            "%P",
            "%w",
            "%W",
            "%C",
            "%D",
            "%F",
            "%R",
            "%T",
            "%h",
            "%n",
            "%t",
            "%%",
            "%:z",
            "%::z",
            "%z",
            "%^a",
            "%^B",
            "%_d",
            "%-m",
            "%_H",
            "%Z",
            "%.f",
            "%3f",
            "%N",
            "%q",
        ];
        let mut differences = Vec::new();
        for zone in &zones {
            for pattern in patterns {
                let ours = english(zone, SUNDAY, pattern);
                let jiff = Timestamp::from_second(SUNDAY).ok().and_then(|timestamp| {
                    jiff::fmt::strtime::format(pattern, &timestamp.to_zoned(zone.clone())).ok()
                });
                if jiff.as_deref() != Some(ours.as_str()) {
                    differences.push(format!("{pattern:?}: jiff {jiff:?}, chrono {ours:?}"));
                }
            }
        }
        differences.dedup();
        assert!(differences.is_empty(), "{}", differences.join("\n"));
    }

    mod month_grid {
        use super::*;

        const NOW: i64 = SUNDAY;

        fn grid(year: i64, month: i64, first_weekday: i64) -> Vec<ClockDay> {
            month_grid(&TimeZone::UTC, NOW, year, month, first_weekday)
        }

        fn days(grid: &[ClockDay]) -> Vec<i32> {
            grid.iter().map(|day| day.day).collect()
        }

        #[test]
        fn a_month_starting_on_each_weekday_has_six_weeks_from_the_first_weekday() {
            let mut first_days = std::collections::BTreeSet::new();
            for (year, month) in
                (2026..=2027).flat_map(|year| (1..=12).map(move |month| (year, month)))
            {
                let first = parts(&TimeZone::UTC, date(&TimeZone::UTC, year, month, 1));
                first_days.insert(first.weekday);
                for first_weekday in [1, 7] {
                    let grid = grid(year, month, first_weekday);
                    assert_eq!(grid.len(), 42, "{year}-{month}");
                    assert_eq!(i64::from(grid[0].weekday), first_weekday);
                    let lead = grid.iter().take_while(|day| !day.in_month).count();
                    assert_eq!(
                        i64::from(
                            first.weekday - 1 + 7 - i32::try_from(first_weekday - 1).unwrap_or(0)
                        ) % 7,
                        i64::try_from(lead).unwrap_or(-1),
                        "{year}-{month} from {first_weekday}"
                    );
                    assert_eq!(grid[lead].day, 1);
                    let inside = grid.iter().filter(|day| day.in_month).count();
                    assert_eq!(i64::try_from(inside).ok(), Some(days_in_month(year, month)));
                    for (before, after) in grid.iter().zip(&grid[1..]) {
                        assert_eq!(after.date - before.date, 86_400.0);
                        assert_eq!(after.weekday, before.weekday % 7 + 1);
                    }
                }
            }
            assert_eq!(first_days.len(), 7, "every weekday was a first");
        }

        #[test]
        fn november_2026_starts_on_a_sunday() {
            let monday = grid(2026, 11, 1);
            assert_eq!(days(&monday)[..8], [26, 27, 28, 29, 30, 31, 1, 2]);
            assert_eq!(
                monday[6].date, 1_793_491_200.0,
                "1 November 2026, 00:00 UTC"
            );
            let sunday = grid(2026, 11, 7);
            assert_eq!(days(&sunday)[..3], [1, 2, 3]);
            assert_eq!(days(&sunday)[41], 12);
        }

        #[test]
        fn february_has_its_length_in_a_leap_and_a_common_year() {
            for (year, length) in [(2024, 29), (2026, 28), (2100, 28), (2000, 29)] {
                let inside = grid(year, 2, 1).iter().filter(|day| day.in_month).count();
                assert_eq!(inside, length, "{year}");
            }
        }

        #[test]
        fn a_month_out_of_range_rolls_into_the_next_or_previous_year() {
            assert_eq!(grid(2026, 0, 1), grid(2025, 12, 1));
            assert_eq!(grid(2026, 13, 1), grid(2027, 1, 1));
            assert_eq!(grid(2026, -11, 7), grid(2025, 1, 7));
        }

        #[test]
        fn a_daylight_saving_month_gives_the_start_of_each_day() {
            let berlin = TimeZone::get("Europe/Berlin").unwrap();
            for month in [3, 10] {
                let grid = month_grid(&berlin, NOW, 2026, month, 1);
                assert_eq!(grid.len(), 42);
                let mut lengths = std::collections::BTreeSet::new();
                for (before, after) in grid.iter().zip(&grid[1..]) {
                    lengths.insert(whole(after.date - before.date));
                }
                assert_eq!(
                    lengths.len(),
                    2,
                    "one day of another length in {month}: {lengths:?}"
                );
                for day in &grid {
                    let at = parts(&berlin, whole(day.date));
                    assert_eq!((at.hour, at.minute, at.second), (0, 0, 0));
                    assert_eq!(at.day, day.day);
                }
            }
        }

        fn whole(seconds: f64) -> i64 {
            #[expect(clippy::cast_possible_truncation, reason = "a test value")]
            {
                seconds as i64
            }
        }

        #[test]
        fn today_is_the_day_of_now_in_the_zone() {
            let todays = |grid: &[ClockDay]| {
                days(
                    &grid
                        .iter()
                        .filter(|day| day.today)
                        .copied()
                        .collect::<Vec<_>>(),
                )
            };
            assert_eq!(todays(&grid(2026, 11, 1)), [8]);
            assert_eq!(
                todays(&grid(2026, 10, 1)),
                [8],
                "a borrowed day is today too"
            );
            assert_eq!(todays(&grid(2026, 6, 1)), Vec::<i32>::new());
            let tokyo = TimeZone::get("Asia/Tokyo").unwrap();
            let late = SUNDAY + 6 * 3600;
            assert_eq!(todays(&month_grid(&tokyo, late, 2026, 11, 1)), [9]);
            assert_eq!(todays(&month_grid(&TimeZone::UTC, late, 2026, 11, 1)), [8]);
        }

        #[test]
        fn a_year_out_of_range_is_empty() {
            for year in [i64::MAX, i64::MIN, 40_000, -40_000, 9999, -9999] {
                let grid = grid(year, 12, 1);
                assert!(grid.is_empty() || grid.len() == 42, "{year}");
            }
            for year in [i64::MAX, i64::MIN, 40_000, -40_000] {
                assert!(grid(year, 1, 1).is_empty(), "{year}");
            }
        }

        #[test]
        fn a_first_weekday_out_of_range_is_clamped() {
            assert_eq!(grid(2026, 11, 0), grid(2026, 11, 1));
            assert_eq!(grid(2026, 11, -9), grid(2026, 11, 1));
            assert_eq!(grid(2026, 11, 8), grid(2026, 11, 7));
            assert_eq!(grid(2026, 11, i64::MAX), grid(2026, 11, 7));
        }
    }
}
