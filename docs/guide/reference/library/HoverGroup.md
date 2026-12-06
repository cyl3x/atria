# HoverGroup

A component of the `@atria` library, declared in `input.slint`.

Keeps the state and the timer of panels that open when the pointer rests on their trigger and
close when it leaves, with delays. A trigger calls `enter(id)` and `leave(id)` from its hover;
the panel of `id` is drawn `if group.active == id` and forwards its own hover to `held` (an id
inside `if` can't be read outside it):

```slint
group := HoverGroup { open-delay: 150ms; held: panel-hover; changed active => { panel-hover = false; } }
wifi-trigger := Rectangle {
    property <bool> hovered: wifi-area.has-hover;
    changed hovered => { if self.hovered { group.enter("wifi"); } else { group.leave("wifi"); } }
    wifi-area := TouchArea { }
}
if group.active == "wifi": TouchArea {
    changed has-hover => { panel-hover = self.has-hover; }
    /* the panel's content as children */
}
```

Moving from the trigger onto the panel doesn't close it: the new area is entered before the old
one is left, and the close timer checks `held` when it fires. A trigger in another component
forwards its hover to the group. The element draws nothing and has no size: put it outside
layouts.

```slint
import { HoverGroup } from "@atria/lib.slint";
```

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `open-delay` | `in` | `duration` | `0ms` | How long the pointer rests on a trigger before its panel opens while none is open. A trigger entered while another panel is open switches at once. |
| `close-delay` | `in` | `duration` | `300ms` | How long after the pointer left the last trigger and the panel the panel closes. |
| `held` | `in` | `bool` | | Whether the open panel's own hover, or a pin, keeps it open: `panel.has-hover \|\| pinned`. |
| `active` | `out` | `string` | | The id of the open panel, empty when none is open. It is emptied when the window hides. |

## Functions

| Signature | Description |
|---|---|
| `function enter(id: string)` | The pointer entered the trigger of `id`. |
| `function leave(id: string)` | The pointer left the trigger of `id`. |
| `function close()` | Closes the open panel at once. |
