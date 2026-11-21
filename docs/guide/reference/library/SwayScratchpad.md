# SwayScratchpad

An enum of the `@atria` library, declared in `sway.slint`.

A window's relation to the scratchpad.

```slint
import { SwayScratchpad } from "@atria/sway.slint";
```

## Values

- `none`: It doesn't belong to the scratchpad.
- `hidden`: It's hidden in the scratchpad: it has no workspace or output.
- `shown`: It belongs to the scratchpad and `scratchpad show` brought it out onto a workspace.
