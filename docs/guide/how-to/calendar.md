# A calendar

A month grid from `Clock`, paged with two arrows.

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Clock } from "@atria/clock.slint";

export component Calendar inherits LayerWindow {
    namespace: "calendar";
    anchors: { top: true, right: true };
    background: #303030;

    property <int> page;
    property <int> year: Clock.format(Clock.now, "%Y").to-float();
    property <int> month: Clock.format(Clock.now, "%m").to-float() + root.page;
    property <float> first: Clock.date(root.year, root.month, 1);
    // Monday is 0
    property <int> offset: Clock.format(root.first, "%u").to-float() - 1;
    property <int> days: Clock.days-in-month(root.year, root.month);

    VerticalLayout {
        padding: 9pt;
        spacing: 6pt;
        HorizontalLayout {
            spacing: 6pt;
            Text { text: "<"; color: white; TouchArea { clicked => { root.page -= 1; } } }
            Text { text: Clock.format(root.first, "%B %Y"); color: white; horizontal-stretch: 1; horizontal-alignment: center; }
            Text { text: ">"; color: white; TouchArea { clicked => { root.page += 1; } } }
        }
        GridLayout {
            spacing: 6pt;
            for index in 7: Text {
                row: 0;
                col: index;
                // 1 January 2024 was a Monday
                text: Clock.format(Clock.date(2024, 1, index + 1), "%a");
                color: #bbbbbb;
                horizontal-alignment: center;
            }
            for day[index] in root.days: Text {
                row: 1 + floor((index + root.offset) / 7);
                col: mod(index + root.offset, 7);
                text: day + 1;
                color: white;
                horizontal-alignment: center;
            }
        }
    }
}
```

- **`Clock.format(time, pattern)`** formats a moment (seconds since the Unix epoch, `Clock.now`'s unit) with strftime patterns in the locale of the shell's environment (`LC_TIME=de_DE.UTF-8` gives German names). `Clock.format-in(time, zone, pattern)` takes an IANA zone, and `Clock.parts(time)` the year, month, day, weekday (1 Monday to 7 Sunday), hour, minute and second as numbers.
- **`Clock.date(year, month, day)`** is the moment a day starts, and `Clock.days-in-month(year, month)` its length. A month past 12 or below 1 rolls over, so paging by an offset needs no arithmetic of your own.
- **Names of weekdays** come from a date whose weekday is known: 1 January 2024 was a Monday.
- **`Clock.now` ticks on the minute** while a counting window reads it. For seconds, `Clock.now-every(1s)` ([tick while shown](timer-while-shown.md)).
- **A grid builds its cells** once per month. For a long list use a `ListView` ([a list from a service](service-list.md)).

Reference: [`Clock`](../reference/library/Clock.md).
