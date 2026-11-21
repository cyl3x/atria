//! The locale of the day and month names, from the environment.

use chrono::Locale;

/// The locale a value of `LC_ALL`, `LC_TIME` or `LANG` names: `de_DE.UTF-8` is `de_DE`, and
/// `de_DE@euro` keeps its modifier where chrono's tables have one for it. `C`, `POSIX` and an empty
/// value are `POSIX` (the English names); `None` for a name the tables don't have.
pub(crate) fn parse(value: &str) -> Option<Locale> {
    let (name, modifier) = value.split_once('@').unwrap_or((value, ""));
    let base = name.split_once('.').map_or(name, |(base, _codeset)| base);
    if matches!(base, "" | "C" | "POSIX") {
        return Some(Locale::POSIX);
    }
    let with_modifier = format!("{base}@{modifier}");
    if !modifier.is_empty()
        && let Ok(locale) = Locale::try_from(with_modifier.as_str())
    {
        return Some(locale);
    }
    Locale::try_from(base).ok()
}

/// The first of the three values that isn't empty, in the order glibc reads them for the time
/// category: `LC_ALL`, `LC_TIME`, `LANG`.
pub(crate) fn pick<'a>(
    lc_all: Option<&'a str>,
    lc_time: Option<&'a str>,
    lang: Option<&'a str>,
) -> Option<&'a str> {
    [lc_all, lc_time, lang]
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
}

/// The locale of this process's environment; `POSIX` when none is set, or when the name isn't one
/// the tables have (logged).
pub(crate) fn from_environment() -> Locale {
    let variable = |name| std::env::var(name).ok();
    let (lc_all, lc_time, lang) = (variable("LC_ALL"), variable("LC_TIME"), variable("LANG"));
    let Some(value) = pick(lc_all.as_deref(), lc_time.as_deref(), lang.as_deref()) else {
        return Locale::POSIX;
    };
    parse(value).unwrap_or_else(|| {
        tracing::warn!(
            locale = value,
            "a locale without day and month names here, English used"
        );
        Locale::POSIX
    })
}

/// The first day of the week in `locale`, 1 (Monday) to 7 (Sunday), from the tables of glibc's
/// `LC_TIME`: its `first_weekday` counts from the day `week_1stday` names. `POSIX`, which is no
/// locale, gives Monday as ISO 8601 does.
pub(crate) fn first_weekday(locale: Locale) -> i32 {
    if locale == Locale::POSIX {
        return 1;
    }
    let first = pure_rust_locales::locale_match!(locale => LC_TIME::FIRST_WEEKDAY);
    let week = pure_rust_locales::locale_match!(locale => LC_TIME::WEEK);
    first_weekday_of(first, week.and_then(|week| week.get(1).copied()))
}

/// glibc's defaults, which a locale that doesn't say otherwise has: the week starts on the day
/// `week_1stday` is, 19971130 (a Sunday).
const SUNDAY_BASED: i64 = 19_971_130;

/// The first weekday from the two numbers glibc keeps: `first_weekday`, counting from 1 at the
/// weekday of the date `week_1stday` (19971130, a Sunday, or 19971201, a Monday).
fn first_weekday_of(first_weekday: Option<i64>, week_1stday: Option<i64>) -> i32 {
    let date = week_1stday.unwrap_or(SUNDAY_BASED);
    let (year, month, day) = (date / 10_000, date / 100 % 100, date % 100);
    let base = i16::try_from(year)
        .ok()
        .zip(i8::try_from(month).ok())
        .zip(i8::try_from(day).ok())
        .and_then(|((year, month), day)| jiff::civil::Date::new(year, month, day).ok())
        .map_or(7, |date| i64::from(date.weekday().to_monday_one_offset()));
    let steps = first_weekday.unwrap_or(1).clamp(1, 7) - 1;
    i32::try_from((base - 1 + steps) % 7 + 1).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_weekday_counts_from_the_day_the_first_week_date_is() {
        // Sunday-based dates: 1 is Sunday, 2 Monday, 7 Saturday
        assert_eq!(first_weekday_of(None, Some(19_971_130)), 7);
        assert_eq!(first_weekday_of(Some(1), Some(19_971_130)), 7);
        assert_eq!(first_weekday_of(Some(2), Some(19_971_130)), 1);
        assert_eq!(first_weekday_of(Some(7), Some(19_971_130)), 6);
        // Monday-based
        assert_eq!(first_weekday_of(Some(1), Some(19_971_201)), 1);
        assert_eq!(first_weekday_of(Some(7), Some(19_971_201)), 7);
        // glibc's defaults, and a date that isn't one
        assert_eq!(first_weekday_of(None, None), 7);
        assert_eq!(first_weekday_of(Some(99), Some(19_971_340)), 6);
    }

    #[test]
    fn a_locale_has_its_first_weekday_and_posix_is_monday() {
        assert_eq!(first_weekday(Locale::en_US), 7);
        assert_eq!(first_weekday(Locale::de_DE), 1);
        assert_eq!(first_weekday(Locale::ar_EG), 6);
        assert_eq!(first_weekday(Locale::POSIX), 1);
    }

    #[test]
    fn a_value_names_a_locale_without_its_codeset() {
        assert_eq!(parse("de_DE.UTF-8"), Some(Locale::de_DE));
        assert_eq!(parse("de_DE"), Some(Locale::de_DE));
        assert_eq!(parse("fr_FR.utf8"), Some(Locale::fr_FR));
    }

    #[test]
    fn a_modifier_is_kept_where_the_tables_have_it_and_dropped_where_they_haven_t() {
        assert_eq!(parse("de_DE.UTF-8@euro"), Some(Locale::de_DE_euro));
        assert_eq!(parse("de_DE@nonsense"), Some(Locale::de_DE));
    }

    #[test]
    fn c_posix_and_empty_are_english_and_an_unknown_name_is_none() {
        for value in ["C", "POSIX", "", "C.UTF-8", "POSIX.UTF-8"] {
            assert_eq!(parse(value), Some(Locale::POSIX), "{value}");
        }
        assert_eq!(parse("xx_YY.UTF-8"), None);
        assert_eq!(parse("german"), None);
    }

    #[test]
    fn the_first_non_empty_variable_wins_in_glibcs_order() {
        assert_eq!(pick(Some("a"), Some("b"), Some("c")), Some("a"));
        assert_eq!(pick(Some(""), Some("b"), Some("c")), Some("b"));
        assert_eq!(pick(None, Some(""), Some("c")), Some("c"));
        assert_eq!(pick(None, None, Some("")), None);
        assert_eq!(pick(None, None, None), None);
    }
}
