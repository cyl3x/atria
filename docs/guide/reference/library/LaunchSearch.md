# LaunchSearch

A global of the `@atria` library, declared in `launchsearch.slint`.

The applications and the config's own items, ranked for a text.

A launcher that mixes sources is the config's to build; this is the one list to rank them in, so
the config doesn't have to. Nothing is read until a counting window wants the applications: one
that calls `search` does, as one that reads `Applications.applications` or calls
`Applications.search` does (the two together are one read).

`search-items` ranks `items` alone and doesn't want the applications read: a launcher view of
the config's own kinds, such as emoji or session actions, doesn't pay for the desktop entries.

`search` is for a binding over a text field, `LaunchSearch.search(field.text, projects, 8)`: it
is answered at once, from the applications as last read, and ranks them together with `items` by
the title first (an exact match, then a prefix, then the start of a word) and then by the fuzzy
match over the title, the detail and the keywords. `Applications.search` ranks the applications
the same way.

## Queries

| Signature | Description |
|---|---|
| `pure callback search(text: string, items: [LaunchSearchItem], limit: int) -> [LaunchSearchItem]` | The applications (as items with the source `applications`) and `items`, ranked for `text`, best first, at most `limit` of them. By the title, case-insensitively: an exact match, then a prefix, then a word that starts with the text, then the fuzzy match over title, detail and keywords (as `Applications.search` weighs them). Within a tier, the match and how often and how lately an item was started decide, then the title. An empty `text` lists all, the most started first. Every word of `text` has to match some field.<br><br>Answered at once from the service's latest state: a binding that calls this runs again at every new state. |
| `pure callback search-items(text: string, items: [LaunchSearchItem], limit: int) -> [LaunchSearchItem]` | `items` alone, ranked for `text` as `search` ranks them: best first, at most `limit` of them (0 for all). The applications aren't in the list, and a call of this doesn't want them read.<br><br>Answered at once from the service's latest state: a binding that calls this runs again at every new state. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback record-launch(source: string, item-id: string)` | command | Counts a start of an item of the config's own for the ranking: it moves up for the same text, as a launched application does. The count is kept in the state directory (`launches.json`). Applications are counted by `Applications.launch`: `record-launch` with the source `applications` does nothing. |

## Use

```slint
import { LaunchSearch } from "@atria/launchsearch.slint";
```

Shown in `examples/features/launch-search`, `examples/cytria`, `examples/noctria`.

How-to: [An application launcher](../../how-to/launcher.md).
