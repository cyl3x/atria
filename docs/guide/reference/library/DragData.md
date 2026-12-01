# DragData

A global of the `@atria` library, declared in `window.slint`.

What a `data-transfer` carries, for the drops a `DropArea` takes and the drags a `DragArea`
offers. Slint code can't look inside a `data-transfer`, so these functions read and build one:
`let content = DragData.read(event.data);` in a `dropped` handler,
`data: DragData.offer({ text: root.title });` on a `DragArea`. They are pure and cheap: each
allocates only its answer.

A `DropArea` takes a text (`text/plain;charset=utf-8`, `UTF8_STRING`, `text/plain`) and a list
of local files (`text/uri-list`); anything else is refused, so the compositor shows no drop and
`can-drop` never runs. A text must be valid UTF-8 and at most 1 MiB. A list is at most 64 KiB
and 512 entries of at most 4096 bytes each, and every entry is a `file:///absolute/path` (or
`file://localhost/…`) with no `..`, query or fragment: one bad entry refuses the whole list, and
the text of the same drag is taken if it has one. Images are not taken. Nothing is taken while
the session is locked.

The content is read once each time a drag enters the window, so the first `can-drop` follows
the enter by a few milliseconds. A source that is slower than a second, too large or not text is
refused for that enter and not asked again while the drag moves on. `can-drop` returns the
action the window takes: `event.proposed-action` is the source's first choice (move, else copy),
the compositor shows it, and a drop is finished with it. A `dropped` that returns
`DragAction.none` cancels the drag at the source. `event.position` is in the window's logical
pixels at every scale. `has-drag` is true while an accepted drag is over the area, also one from
another program, and false again when the drag leaves, the window hides, the session locks or a
reload replaces the window. A drop can carry both a text and paths; read it once into a `let`
where a handler needs both. A compositor without `wl_data_device_manager` version 3 doesn't
tell a source's actions, and a drop is then a copy.

A `DragArea` whose `data` is built with `offer` starts a drag that other programs take as well.
It offers the text (as `text/plain;charset=utf-8`, `UTF8_STRING` and `text/plain`) and the
absolute paths (as a `text/uri-list` of percent-encoded `file://` URLs). Data with neither stays
a drag inside the window, and so does a `DragArea` whose data is only an image. Whatever program
is under the pointer gets the text and the paths when it asks for them, so no secret belongs in
a `DragArea`'s `data`. A `DropArea` of this window or of another one of the shell takes the
drag as it takes one from another program: a text or paths, nothing else of the data.

`drag-finished(action)` runs once when the drag is over: `copy` or `move` is the action the
target chose when it said it was done, `none` when the drag was cancelled (released over
nothing, the target refused or died, no target finished within ten seconds of the drop, or the
drag lasted five minutes). A drag that can't start goes on inside the window: a second button
held, a locked session, another drag under way, a `data` with no text or path, a `DragArea` that
allows neither copy nor move, no press or touch of this window to start from, a compositor
without drag and drop, or one that refuses the start. The window stays shown while its own drag
is under way: a hide, a toggle, `hide-after`, a group's other window or Escape waits until it
has ended. During the drag the window sees no pointer (it gets a leave) and no key. `drag-image`
is the icon that follows the pointer: at most 256x256 pixels, none for a larger or empty one. A
drag started in a `PopupWindow` may be cut short, because the compositor may close the popup
when the drag takes the pointer.

## Queries

| Signature | Description |
|---|---|
| `pure callback read(data: data-transfer) -> DragContent` | What `data` carries. A path that isn't valid UTF-8 is left out. |
| `pure callback offer(content: DragContent) -> data-transfer` | Data that offers `content`. A relative path is dropped, because only absolute ones can go to another program; empty content gives empty data. |

## Use

```slint
import { DragData } from "@atria/lib.slint";
```

Shown in `examples/features/drag-data`.

How-to: [Dragging text and files in and out of windows](../../how-to/drag-and-drop.md).
