# HyprlandLanguage

An enum of the `@atria` library, declared in `hyprland.slint`.

The language the running Hyprland takes its dispatchers in: Lua from 0.57 (and 0.55, 0.56 with a
Lua config), hyprlang before.

```slint
import { HyprlandLanguage } from "@atria/hyprland.slint";
```

## Values

- `lua`: Lua: `hl.dsp.exec_cmd("foot")`.
- `hyprlang`: hyprlang: `exec foot`.
