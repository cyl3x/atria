# SystemDisk

A struct of the `@atria` library, declared in `system.slint`.

A filesystem's size in bytes, as `System.disk` answers it. `df`'s percentage is
`used / (used + available)`, which a config can match: `available` leaves out the free blocks
only root may use, and `used` doesn't count them.

```slint
import { SystemDisk } from "@atria/system.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `total` | `float` | The filesystem's size. |
| `used` | `float` | `total` minus all free blocks, those only root may use too. |
| `available` | `float` | What an unprivileged user can still write. |
