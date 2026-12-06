# Shell

A global of the `@atria` library, declared in `window.slint`.

Shows and hides the windows that start hidden (`LayerWindow.starts-hidden`), by
their namespace. Any window's code can call them.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `config-dir` | `in` | `string` | The absolute path of the config directory this shell loaded (`atria --config`, or the default), set before any binding reads it: `Shell.config-dir + "/cover.png"` is a file of the config for `Images.cover` or a program. |

## Actions

| Signature | Description |
|---|---|
| `callback show(namespace: string)` | Shows the hidden window with this namespace. `Surface.argument` is empty in it. |
| `callback show-with(namespace: string, argument: string)` | Shows the hidden window with this namespace and hands it `argument`, which it reads as `Surface.argument` before its `shown()` and its first frame, and keeps until the next show. A window that is shown takes the new argument too, so a panel that is open switches its content: `Shell.show-with("panel", "network")`. |
| `callback hide(namespace: string)` | Hides the window with this namespace. |
| `callback toggle(namespace: string)` | Shows the hidden window with this namespace if it is hidden, hides it otherwise. A `per-output` window is hidden when any of its instances is shown. |
| `callback show-on(namespace: string, output: string)` | Shows the instance of the hidden `per-output` window with this namespace on the output with this name (`Screen.name`, `DP-1`) and no other: a panel on the output whose bar was clicked is `Shell.show-on("panel", Screen.name)`. Shows nothing when no instance is on that output. |
| `callback hide-on(namespace: string, output: string)` | Hides the instance of the `per-output` window with this namespace on that output. |
| `callback toggle-on(namespace: string, output: string)` | Shows the instance on that output if it is hidden, hides it otherwise. |
| `callback reload()` | Reloads the settings and the config, as `atria msg reload` does; a config that doesn't compile leaves the running one. It is queued, not run at once. A call that arrives while the previous reload's windows are still settling is dropped with a warning, so a handler that reloads when its window is created doesn't loop. |

## Use

```slint
import { Shell } from "@atria/lib.slint";
```

Shown in `examples/cytria`, `examples/gnotria`, `examples/noctria`, `examples/features/keys` and 5 more.

How-to: [A bar on every output](../../how-to/bar-per-output.md), [A panel the bar opens](../../how-to/panel-window.md), [A window that opens on a tab](../../how-to/window-argument.md).
