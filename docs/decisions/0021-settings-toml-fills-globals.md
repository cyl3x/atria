# 0021. A config's windows are the components `shell.slint` exports; `settings.toml` fills the config's globals

Status: accepted

## Context

A config needs to name its windows and take user values (colours, paths, flags) without a second manifest to keep in step.

## Decision

- A config's windows are the components its `shell.slint` exports that inherit the library's window kinds (`LayerWindow`, `LockWindow`, `NormalWindow`, `Logic`). They say where they appear through the window's own properties.
- `settings.toml` beside it fills the config's own globals. The top-level keys fill the properties of the `Settings` global by name; a `[table]` fills the properties of another global of the config by the table's name. A value that does not fit its property is reported at its place in the file and keeps the default. Tables that name a library or script global are refused.
- The conversion of values (numbers, strings, colours, lengths, arrays, structs) is part of the promised interface ([0006](0006-public-interface-promise.md)).
- A few top-level keys belong to the runtime and never reach the config (`lock`, for the authentication methods, [0030](0030-authentication-methods.md)).
- The runtime reaches what the interpreter does not expose by compiling a generated root that re-exports `shell.slint` and the library's globals; windows copy their placement into the per-window `Placement` global in `init`.

## Consequences

- The config stays in one language, and its settings are typed by its own declarations.
- A reload re-reads `settings.toml`; a file that does not parse leaves the defaults at startup and the last values on reload.

## Alternatives considered

- A manifest of windows and settings: a second place to keep in step.
- Per-window `out property <Placement>` declared by each config: a convention the compiler cannot check.
