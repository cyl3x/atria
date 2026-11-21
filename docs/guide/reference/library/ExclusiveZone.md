# ExclusiveZone

An enum of the `@atria` library, declared in `window.slint`.

The space a window keeps other windows out of. `respect` (the default) reserves nothing and stays
clear of what others reserve; `ignore` reserves nothing and extends under it; `auto` reserves the
window's own depth along the edge it's anchored to, as bars do; `reserve` reserves
`exclusive-size` along that edge, whatever the window's size.

```slint
import { ExclusiveZone } from "@atria/lib.slint";
```

## Values

- `respect`: Reserves nothing and stays clear of what others reserve (the default).
- `ignore`: Reserves nothing and extends under what others reserve.
- `auto`: Reserves the window's own depth along the edge it is anchored to, as bars do.
- `reserve`: Reserves `exclusive-size` along that edge, whatever the window's size.
