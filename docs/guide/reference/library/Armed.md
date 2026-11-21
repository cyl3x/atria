# Armed

A component of the `@atria` library, declared in `window.slint`.

Says when a consent window may act: `armed` is false while the window is hidden and for `delay`
after its first frame is on screen, then true. A window that asks the user to approve something
(a screen-share chooser, a password prompt, a confirmation) takes the keyboard when it appears,
so a key or click meant for another window can land in it just as it maps. Put `armed := Armed { }`
in the window and act on a key or click only `if armed.armed`; the window shows what it asks as
before, and what it ignores is dropped, not kept.

It restarts when the window is shown again, and whenever `key` changes while it is shown (give it
the id of the request the dialog shows, so a new request disarms it too). Act on `!event.repeat`
as well: a key held down repeats into a window that arms under it. It has no size: put it
outside layouts, or it takes a slot and the layout's spacing. Nothing wakes while it is armed
or hidden.

```slint
import { Armed } from "@atria/lib.slint";
```

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `delay` | `in` | `duration` | `500ms` | How long after the first frame the window stays disarmed. |
| `key` | `in` | `string` | | A change of this while the window is shown disarms it again for `delay`. |
| `armed` | `out` | `bool` | `root.elapsed && Surface.visible` | Whether the window is on screen and `delay` has passed since its first frame. |
