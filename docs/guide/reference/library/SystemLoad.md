# SystemLoad

A struct of the `@atria` library, declared in `system.slint`.

How many tasks are running or waiting to run, averaged over 1, 5, and 15 minutes.

```slint
import { SystemLoad } from "@atria/system.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `one` | `float` | The average over 1 minute. |
| `five` | `float` | The average over 5 minutes. |
| `fifteen` | `float` | The average over 15 minutes. |
