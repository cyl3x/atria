# Niri

A global of the `@atria` library, declared in `niri.slint`.

What only niri has: the overview and raw actions. A config that imports `Niri` is niri-specific;
windows and workspaces are `Compositor`'s.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches niri; the rest is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `overview-open` | `in` | `bool` | Whether the overview is open. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-overview-open(open: bool)` | setter | Opens the overview, or closes it. |
| `callback action(json: string)` | command | Runs a niri action as JSON, as `niri msg action` does with `--json`: one object whose key is the action, such as `{"FocusWindowPrevious": {}}` or `{"Spawn": {"command": ["foot"]}}`. Text that isn't one JSON object, and an action niri refuses, are logged. |

## Use

```slint
import { Niri } from "@atria/niri.slint";
```
