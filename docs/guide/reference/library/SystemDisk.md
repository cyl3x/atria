# SystemDisk

A struct of the `@atria` library, declared in `system.slint`.

A filesystem's size in bytes, as `System.disk` answers it. `df`'s percentage is
`used / (used + available)`, which a config can match: `used` counts the blocks only root may
use, `available` does not.

```slint
import { SystemDisk } from "@atria/system.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `total` | `float` | The filesystem's size. |
| `used` | `float` | `total` minus the free blocks, those only root may use included. |
| `available` | `float` | What an unprivileged user can still write. |
