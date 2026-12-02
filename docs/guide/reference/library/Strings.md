# Strings

A global of the `@atria` library, declared in `strings.slint`.

Text and number functions for bindings, which Slint's expressions lack. Patterns are regular
expressions in Rust's syntax; one that doesn't parse matches nothing. Always there; nothing
starts when a config imports `Strings`.

## Queries

| Signature | Description |
|---|---|
| `pure callback matches(pattern: string, text: string) -> bool` | Whether `pattern` matches somewhere in `text`. |
| `pure callback replace(pattern: string, text: string, with: string) -> string` | `text` with every match of `pattern` replaced by `with`, where `$1` names a group. |
| `pure callback capture(pattern: string, text: string) -> string` | The first group of `pattern`'s first match in `text`, or the whole match when the pattern has no group; empty when nothing matches. |
| `pure callback split(text: string, separator: string) -> [string]` | `text` cut at every `separator`; the whole text when the separator is empty. |
| `pure callback first-match(patterns: [string], text: string) -> int` | The index of the first of `patterns` that matches somewhere in `text`; -1 when none does. A pattern that doesn't parse matches nothing. |
| `pure callback join(items: [string], separator: string) -> string` | `items` with `separator` between them. |
| `pure callback trim(text: string) -> string` | `text` without whitespace at either end. |
| `pure callback lower(text: string) -> string` | `text` in lower case. |
| `pure callback upper(text: string) -> string` | `text` in upper case. |
| `pure callback number(value: float, decimals: int) -> string` | `value` with `decimals` digits after the point, from 0 to 10. A NaN or an infinity is 0. |
| `pure callback bytes(bytes: float) -> string` | A size in bytes for people: `512 B`, `1.4 KiB`, `3.2 GiB`. A NaN or an infinity is `0 B`. |
| `pure callback duration(d: duration) -> string` | A duration for people, rounded to the second: `45 s`, `12 min`, `2 h 05 min`, `3 d 4 h`. `Strings.duration(7500s)` is `2 h 05 min`. A negative one answers empty. |
| `pure callback filter(items: [string], query: string) -> [string]` | The `items` that match `query`, in their order, by the rule `LaunchSearch` lists by.<br><br>The query is split at spaces into words, and every word has to match an item. A word matches fuzzily, its letters in order (`ffx` finds `Firefox`). Case is ignored unless the word has a capital, and so are accents unless it has one. An item that starts with the query, or has a word that starts with it, matches whatever its characters. `^word` has to start the item, `word$` end it, `'word` has to be in it as it is, and `!word` has to not match. An empty query, or one of spaces, answers all `items`. |

## Use

```slint
import { Strings } from "@atria/strings.slint";
```

Shown in `examples/cytria`, `examples/gnotria`, `examples/noctria`, `examples/features/applications` and 6 more.
