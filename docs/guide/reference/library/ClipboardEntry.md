# ClipboardEntry

A struct of the `@atria` library, declared in `clipboard.slint`.

One entry of the history.

```slint
import { ClipboardEntry } from "@atria/clipboard.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `int` | Unique and never reused while the shell runs: what the actions take. |
| `pinned` | `bool` | Whether the entry is pinned: it stays when the quota evicts and `clear-history` runs. |
| `time` | `float` | When it was last copied, in seconds since the Unix epoch (`Clock.now`'s unit). |
| `kind` | [`ClipboardKind`](ClipboardKind.md) | Never `secret`: those are not kept. |
| `mime-types` | \[`string`\] | The formats the owner offered. |
| `text` | `string` | The text of a `text` entry; empty for the others, which keep their formats and size only. |
| `size` | `float` | The size in bytes. |
