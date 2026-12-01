# Applications

A global of the `@atria` library, declared in `applications.slint`.

The installed desktop applications, which can be searched and launched.

The applications come from the desktop entries in `$XDG_DATA_HOME/applications` and the
`applications` directory of each of `$XDG_DATA_DIRS`. Entries that are hidden, that aren't for
this desktop (`OnlyShowIn`, `NotShowIn`), whose `TryExec` isn't installed, or that aren't
applications are left out. Nothing is read until a counting window wants the applications: one
that reads `applications` or calls `search` does. The directories are read each time that turns
on and followed while it stays on.

`search` is for a binding over a text field, `Applications.search(field.text, 8)`.

`entry-for` and `launch` don't need the list: a dock that shows its windows' applications asks
`Applications.entry-for(window.app-id)` and calls `launch` without wanting every application in
every window.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `applications` | `in` | \[[`ApplicationEntry`](ApplicationEntry.md)\] | Every application, ordered by name without regard to case. Rows are keyed by `id`. Empty until a counting window wants the applications for the first time; after that, as they were last read.<br><br>Kept current only while a counting window reads it. |

## Queries

| Signature | Description |
|---|---|
| `pure callback search(text: string, limit: int) -> [ApplicationEntry]` | The applications that match `text`, best first, at most `limit` of them (0 for all). By the title first (an exact match, then a prefix, then the start of a word), then by the match and the launches, then by the title. Every word of `text` has to match a name, generic name, keyword, program name or comment (fuzzily: `ffx` finds Firefox), the name counting most and the comment least; what was launched often and lately ranks higher. An empty `text` lists all, the most launched first.<br><br>Answered from the applications as last read.<br><br>Answered at once from the service's latest state: a binding that calls this runs again at every new state.<br><br>A counting window that calls this reads `applications` too. |
| `pure callback entry-for(app-id: string) -> ApplicationEntry` | The desktop entry of the application whose windows carry `app-id`, a window's `app-id`, found without the list of applications: the entry named after the id (also in lower case), else the one whose `StartupWMClass` is the id in any case. `launches` is the shell's count. An entry with an empty `id` while it is looked up, and when there is none, such as for an entry that is `NoDisplay` or `Hidden`.<br><br>`Applications.entry-for(window.app-id).name` is the name of a window's application.<br><br>The answer arrives later: until it does, this returns one whose fields are all zero, empty or false. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback launch(application-id: string, action-id: string)` | command | Starts the application `application-id`, an `id` of `Applications.applications`, or its action `action-id`, an `id` of its `actions` (empty for the application itself). It starts outside the shell's own process, so it outlives a restart, and the launch is counted. While no window wants the applications, the one entry is read for the launch; while one does, the list is used. An `application-id` that has no entry is ignored, as is a launch that fails (the log says why). The application gets an xdg-activation token for the window that called, in `XDG_ACTIVATION_TOKEN`, so the compositor places its first window where the user was and a running application can raise its window. |

## Use

```slint
import { Applications } from "@atria/applications.slint";
```

Shown in `examples/features/applications`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 1 more.

How-to: [A dock](../../how-to/dock.md), [An application launcher](../../how-to/launcher.md).
