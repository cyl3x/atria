# Clock

A global of the `@atria` library, declared in `clock.slint`.

The time now, and functions to write and compute dates in the local time zone.

It wakes the shell only as often as a window shows it: on the minute, or every second while a
binding asks `now-every(1s)`, or each second until an end `remaining` is asked about.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `now` | `in` | `float` | Seconds since the Unix epoch, a whole number of them, as of the last tick. Ticks fall on whole multiples of the interval on the wall clock.<br><br>Read every 60 s while a counting window reads it, or at the shortest interval a binding asks with `now-every(interval)`. |
| `first-weekday` | `in` | `int` | The first day of the week in the locale of the shell's environment (`LC_ALL`, `LC_TIME`, `LANG`), numbered like `parts`' `weekday`: 1 (Monday) to 7 (Sunday). It is 7 for `en_US`, 1 for `de_DE`, and 1 for `C`, `POSIX` and a locale the shell doesn't know. Read once at start. |

## Queries

| Signature | Description |
|---|---|
| `pure callback now-every(interval: duration) -> float` | `now`, read at least every `interval` while the window counts, and the same value as the property: every reader sees it at the shortest interval asked. An interval of 0 asks nothing; one under 100 ms reads every 100 ms. |
| `pure callback format(time: float, pattern: string) -> string` | `time` (seconds since the Unix epoch, like `now`) in the local time zone, written with a strftime pattern: `%H:%M`, `%a, %d.%m, %H:%M`, `%A, %-d. %B %Y`, `%V` for the ISO week.<br><br>The names of days and months (`%a %A %b %B`, `%p`) and the formats `%x %X %c %r` follow the locale of the shell's environment (`LC_ALL`, `LC_TIME`, `LANG`), read once at start; `C`, `POSIX` and a locale the shell doesn't know give English. `%^a` (and `%^B`, `%^p`, …) write the name in capitals. The directives take `-`, `_` and `0` as padding flags and no width: a pattern with a width such as `%5a` or `%3d`, or one that doesn't parse, comes back as it is. A `time` out of range gives an empty text. |
| `pure callback parts(time: float) -> ClockParts` | `time` (seconds since the Unix epoch, like `now`) as numbers in the local time zone, where a calendar or a clock face computes with them instead of parsing `format`'s text. A `time` that isn't a finite number, or is out of range, gives all zeros. Names of months and days are `format`'s: `parts` has only numbers. |
| `pure callback format-in(time: float, zone: string, pattern: string) -> string` | `format` in the time zone `zone`, an IANA name from the system's zoneinfo (`UTC`, `Europe/Berlin`, `America/New_York`); a name the system doesn't know (logged) counts as `UTC`. |
| `pure callback date(year: int, month: int, day: int) -> float` | The start of a day in the local time zone, in seconds since the Unix epoch; 0 for a date out of range.<br><br>A month outside 1 to 12 counts on into the next or back into the previous year, as calendars paging through months need, and a day outside the month the same way: 0 is the last day of the previous month, 32 of January is 1 February. `date(y, m, d + 7)` is a week on, which needs no `+ 43200` against daylight saving. |
| `pure callback days-in-month(year: int, month: int) -> int` | How many days a month has, 0 for one out of range; months outside 1 to 12 count as for `date`. |
| `pure callback month-grid(year: int, month: int, first-weekday: int) -> [ClockDay]` | The 42 days (six weeks) of a month view in calendar order, from the week that holds the 1st, which starts on `first-weekday` (1 Monday to 7 Sunday like `Clock.first-weekday`; outside it, the nearest). A month outside 1 to 12 counts on into the next or back into the previous year, as for `date`; a year out of range gives an empty list.<br><br>`today` turns at midnight, which the minute tick of `now` finds; the list keeps its rows otherwise, so a `for` over it is not rebuilt.<br><br>Answered at once from the service's latest state: a binding that calls this runs again at every new state.<br><br>A counting window that calls this reads `now` too. |
| `pure callback remaining(end: float) -> duration` | The time left until `end`, a moment in seconds since the Unix epoch like `now`, rounded up to whole seconds and never below 0: `Strings.duration(Clock.remaining(Lock.retry-end))` counts down.<br><br>While a counting window asks, the service answers on each second boundary relative to `end`, once more with 0 at `end`, and then no more. Every ask shares one timer.<br><br>The answer arrives later: until it does, this returns `0`. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |

## Use

```slint
import { Clock } from "@atria/clock.slint";
```

Shown in `examples/features/clock`, `examples/cytria`, `examples/gnotria`, `examples/greeter` and 6 more.

How-to: [A calendar](../../how-to/calendar.md), [Ticking only while shown](../../how-to/timer-while-shown.md).
