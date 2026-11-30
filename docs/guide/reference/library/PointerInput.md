# PointerInput

An enum of the `@atria` library, declared in `window.slint`.

Which parts of a window take pointer input: all of it (the default), none (clicks reach what's
under it), or the window's `InputRegion` elements only.

```slint
import { PointerInput } from "@atria/lib.slint";
```

## Values

- `all`: Every part of the window takes pointer input (the default).
- `none`: No part does: clicks reach what is under the window.
- `regions`: Only the window's `InputRegion` elements do.
