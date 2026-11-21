# ApplicationEntry

A struct of the `@atria` library, declared in `applications.slint`.

An installed application, from its desktop entry.

```slint
import { ApplicationEntry } from "@atria/applications.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The desktop file id, such as `firefox.desktop`; what `launch` takes. |
| `name` | `string` | The name, in the user's language where the entry has it. |
| `generic-name` | `string` | What kind of application it is, such as "Web Browser"; empty without one. |
| `comment` | `string` | A line about it; empty without one. |
| `icon` | `string` | The icon as the entry names it: an icon theme name, or an absolute path to a picture; empty without one. `Icons.app-icon(entry.id, size)` shows either; `Icons.icon` takes names only. |
| `terminal` | `bool` | Whether it runs in a terminal. |
| `categories` | \[`string`\] | The desktop entry's `Categories`, such as `Utility` and `TextEditor`, in the entry's order; empty without any. The names are the specification's, not translated. |
| `actions` | \[[`ApplicationAction`](ApplicationAction.md)\] | The extra things it offers, such as "New Window", in the entry's order. |
| `launches` | `int` | How often it was launched through the shell. |
