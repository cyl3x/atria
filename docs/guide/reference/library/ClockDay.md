# ClockDay

A struct of the `@atria` library, declared in `clock.slint`.

A day of a month view, in the local time zone.

```slint
import { ClockDay } from "@atria/clock.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `date` | `float` | The start of the day, in seconds since the Unix epoch, as `date` gives it. |
| `day` | `int` | The day of the month, from 1. |
| `weekday` | `int` | The day of the week, 1 (Monday) to 7 (Sunday), as ISO 8601 counts. |
| `in-month` | `bool` | Whether the day is in the month the view shows, not in a week it borrows from the neighbouring months. |
| `today` | `bool` | Whether `now` is in the day. |
