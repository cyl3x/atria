# Decorations

An enum of the `@atria` library, declared in `window.slint`.

Who draws a `NormalWindow`'s title bar and border: the config (`client`, the default) or the
compositor (`server`). sway honours `server` on floating windows and always decorates tiled ones;
Hyprland always decorates.

```slint
import { Decorations } from "@atria/lib.slint";
```

## Values

- `client`: The config draws the title bar and border (the default).
- `server`: The compositor draws them.
