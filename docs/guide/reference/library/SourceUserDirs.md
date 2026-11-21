# SourceUserDirs

A struct of the `@atria` library, declared in `sources.slint`.

The user's well-known directories, as absolute paths.

```slint
import { SourceUserDirs } from "@atria/sources.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `desktop` | `string` | The desktop folder, `~/Desktop` unless the user chose another. |
| `documents` | `string` | The documents folder, `~/Documents` unless the user chose another. |
| `downloads` | `string` | The downloads folder, `~/Downloads` unless the user chose another. |
| `music` | `string` | The music folder, `~/Music` unless the user chose another. |
| `pictures` | `string` | The pictures folder, `~/Pictures` unless the user chose another. |
| `videos` | `string` | The videos folder, `~/Videos` unless the user chose another. |
