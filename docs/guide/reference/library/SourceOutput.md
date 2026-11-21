# SourceOutput

A struct of the `@atria` library, declared in `sources.slint`.

What a source printed: the answer to `Sources.output`.

```slint
import { SourceOutput } from "@atria/sources.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `text` | `string` | The latest value, trimmed: empty before the first read, and while the source prints nothing. It stays after the source failed, and goes when no counting window asks about the source any more. |
