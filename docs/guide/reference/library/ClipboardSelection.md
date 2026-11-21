# ClipboardSelection

A struct of the `@atria` library, declared in `clipboard.slint`.

The current selection.

```slint
import { ClipboardSelection } from "@atria/clipboard.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `kind` | [`ClipboardKind`](ClipboardKind.md) | What the selection is, by the formats it offers. |
| `mime-types` | \[`string`\] | The formats the owner offers, in the owner's order, such as `text/plain;charset=utf-8`. |
| `has-text` | `bool` | Whether `text` is known: a `text` selection the owner has written out, within 4 MiB. |
| `text` | `string` | The text, empty without `has-text`. |
| `has-size` | `bool` | Whether `size` is known: the text, or an image once it was counted (up to 64 MiB). |
| `size` | `float` | The size in bytes. |
