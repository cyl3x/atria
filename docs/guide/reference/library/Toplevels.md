# Toplevels

A global of the `@atria` library, declared in `toplevels.slint`.

The windows the compositor lists, on any compositor with `ext-foreign-toplevel-list-v1` or
`wlr-foreign-toplevel-management`, from the protocols service.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the compositor and the compositor has a protocol that lists windows; `availability` is `not-supported` when it has none. The list is empty while it isn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `toplevels` | `in` | \[[`Toplevel`](Toplevel.md)\] | Every window, most recently activated first; windows not activated since the service started to watch them follow in the order the compositor announced them. The `id`s stay put.<br><br>Kept current only while a counting window reads it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback activate(toplevel-id: string)` | command | Gives the window `toplevel-id` the keyboard focus, and shows it if it is minimized. Does nothing for a window that isn't `controllable`. |
| `callback close(toplevel-id: string)` | command | Asks the window `toplevel-id` to close. Does nothing for a window that isn't `controllable`. |
| `callback set-minimized(toplevel-id: string, minimized: bool)` | setter on `toplevel-id` | Minimizes the window `toplevel-id`, or restores it. Does nothing for a window that isn't `controllable`. |

## Use

```slint
import { Toplevels } from "@atria/toplevels.slint";
```

Shown in `examples/features/toplevels`, `examples/cytria`, `examples/features/capture`, `examples/features/chooser` and 2 more.

How-to: [A screen-share chooser](../../how-to/screen-share-chooser.md), [A taskbar](../../how-to/window-list.md).
