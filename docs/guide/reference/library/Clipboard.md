# Clipboard

A global of the `@atria` library, declared in `clipboard.slint`.

The clipboard's selection, and a history of what was copied, on any compositor with
`ext-data-control-v1` or `wlr-data-control`, from the protocols service.

Reading the selection asks its owner to write it out, which wakes the owner at every copy:
nothing is read, and nothing kept, unless a counting window reads it. Clipboard contents never
reach a log or a disk; the history lives in memory and is gone when no `ClipboardHistory` is
placed.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the compositor and the compositor has a data control protocol and a seat; `availability` is `not-supported` when it hasn't. The rest is empty while it isn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `has-selection` | `in` | `bool` | Whether something is selected. |
| `selection` | `in` | [`ClipboardSelection`](ClipboardSelection.md) | The selection; meaningful while `has-selection`.<br><br>Kept current only while a counting window reads it. |
| `history` | `in` | \[[`ClipboardEntry`](ClipboardEntry.md)\] | The history, newest copy first: text up to the quota, other entries as their formats and size. A copy that is in the history already moves to the front. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-text(text: string)` | setter | Makes the text the selection. Needs no read of the clipboard: the service opens what it needs for the write, and serves the text until another client copies something (only the one selection the shell set is kept, in memory).<br><br>Does nothing, and logs a warning, while `available` is false. |
| `callback copy(entry-id: int)` | command | Makes a history entry's text the selection, served as `set-text`'s. Does nothing for an entry that isn't `text`. |
| `callback set-pinned(entry-id: int, pinned: bool)` | setter on `entry-id` | Pins or unpins a history entry. |
| `callback remove(entry-id: int)` | command | Drops a history entry, pinned or not. |
| `callback clear-history()` | command | Drops the unpinned history entries. |

## Use

```slint
import { Clipboard } from "@atria/clipboard.slint";
```

Shown in `examples/features/clipboard`, `examples/cytria`, `examples/noctria`, `examples/features/calculator`.

How-to: [A clipboard history](../../how-to/clipboard.md).
