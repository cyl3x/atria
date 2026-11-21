# PointerInput

An enum of the `@atria` library, declared in `window.slint`.

Which parts of a window take pointer input: all of it (the default), none (clicks reach what's
under it), or the `pointer-regions` only.

```slint
import { PointerInput } from "@atria/lib.slint";
```

## Values

- `all`: Every part of the window takes pointer input (the default).
- `none`: No part does: clicks reach what is under the window.
- `regions`: Only the `pointer-regions` do.
