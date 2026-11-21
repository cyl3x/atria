# LaunchSearchItem

A struct of the `@atria` library, declared in `launchsearch.slint`.

A row of a launcher: an installed application, or an item of the config's own.

```slint
import { LaunchSearchItem } from "@atria/launchsearch.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `source` | `string` | `applications` for desktop entries; the config's own name for its items, such as `code`. |
| `id` | `string` | The desktop file id, or the config's id (a project's path); what `Applications.launch` or the config's own start takes. |
| `title` | `string` | What a match counts most. |
| `detail` | `string` | Counts less: an application's generic name, or its comment without one; a path. |
| `icon` | `string` | A theme name or a path, for `Icons`; empty when none. |
| `keywords` | `string` | Counts least; space-separated. |
| `launches` | `int` | In answers: how often it was started. An application's count is `Applications`'; an item's is the number of `record-launch` calls. |
