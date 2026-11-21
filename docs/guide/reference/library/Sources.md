# Sources

A global of the `@atria` library, declared in `sources.slint`.

Values from commands and files, for what no service covers (a custom bar module). A source runs
while a counting window's binding calls `Sources.output` with it: the call is the request, so a
hidden window reads nothing.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `user-dirs` | `in` | [`SourceUserDirs`](SourceUserDirs.md) | The user's well-known folders, from `user-dirs.dirs` in `$XDG_CONFIG_HOME` (`~/.config`): the folder the user chose, else the English name under the home directory. Empty until a counting window reads it for the first time, and while `$HOME` isn't set. It follows the file while a counting window reads it.<br><br>Kept current only while a counting window reads it. |

## Queries

| Signature | Description |
|---|---|
| `pure callback output(source: Source) -> SourceOutput` | What the source prints; its `text` is empty until the source has a value. A source that fails keeps its last value, and the log says why. The call is the request: the source runs while a counting window's binding depends on the call, the same source in several windows runs once, and the binding runs again when the answer changes. Call it with the same `source` each time: two equal ones are one source, and one that differs in any field is another.<br><br>The answer arrives later: until it does, this returns one whose fields are all zero, empty or false. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback refresh(source: Source)` | command | Reads the source again now, as when what it shows may have changed. Does nothing for a source that no counting window asks about. |

## Use

```slint
import { Sources } from "@atria/sources.slint";
```

Shown in `examples/features/sources`, `examples/cytria`, `examples/gnotria`, `examples/noctria`.

How-to: [Running a command](../../how-to/commands.md), [Ticking only while shown](../../how-to/timer-while-shown.md).
