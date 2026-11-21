# ClockParts

A struct of the `@atria` library, declared in `clock.slint`.

A time broken into calendar fields, in the local time zone.

```slint
import { ClockParts } from "@atria/clock.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `year` | `int` | The year, such as 2026. |
| `month` | `int` | The month, 1 (January) to 12. |
| `day` | `int` | The day of the month, from 1. |
| `weekday` | `int` | The day of the week, 1 (Monday) to 7 (Sunday), as ISO 8601 counts. |
| `hour` | `int` | The hour, 0 to 23. |
| `minute` | `int` | The minute, 0 to 59. |
| `second` | `int` | The second, 0 to 59. |
