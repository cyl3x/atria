# DragContent

A struct of the `@atria` library, declared in `window.slint`.

What a drag carries that a program can take: a text, the absolute paths of files, or both.

```slint
import { DragContent } from "@atria/lib.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `text` | `string` | The text; empty when there is none. |
| `paths` | \[`string`\] | The absolute paths of the files; empty when there are none. |
