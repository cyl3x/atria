# settings.toml

`settings.toml` is an optional file in the config directory. It overrides the defaults a config declares in Slint, for values that come from Nix or for adjusting someone else's config without editing it. With no file everything works at its Slint defaults. A change to the file is picked up when the shell reloads (`atria msg reload`), and as you save it when the shell runs with `--hot` (`programs.atria.hotReload`).

Every top-level key sets the property of the same name in the config's own `Settings` global. A config declares the settings it reads there, with defaults:

```slint
export struct Rule { app-id: string, glyph: string }

export global Settings {
    in property <string> title: "Shell";
    in property <int> count: 2;
    in property <color> highlight: #83a598;
    in property <[string]> items: [];
    in property <[Rule]> rules: [];
}
```

The runtime converts each value to the property's declared type:

| Slint type | TOML value |
|---|---|
| `string`, `int`, `float`, `bool` | a string, integer, float, boolean |
| `color`, `brush` | `"#rrggbb"` or `"#rrggbbaa"`; a `brush` takes a plain colour only |
| `length` | a number of points (`1pt` is 4/3 logical pixels), or a string with a unit, `"12px"` or `"9pt"` |
| `duration` | a number of milliseconds, or a string with a unit, `"120ms"` or `"1.5s"` |
| `physical-length` | a number of physical pixels (`1phx`) |
| `relative-font-size` | a number of `rem` |
| `angle` | a number of degrees |
| `percent` | a number of percent: `50` is `50%` |
| an `enum` | the variant's name as a string |
| a `struct` | a table with the struct's field names, converted field by field |
| `[T]` | an array of `T`; an array of tables fills an array of structs, even when the default is empty |

A table converts field by field, nested tables too: a field the table leaves out keeps the property's default, and a field that is unknown or has the wrong type is reported with its path (`theme.acent`) while the other fields still apply. An array converts whole or not at all.

A table that is not a `Settings` property fills the config's exported global of that name in `PascalCase` (`[theme]` fills `Theme`, `[bar-layout]` fills `BarLayout`), each key its `in` or `in-out` property, converted by the table above. The library has no theme: a config declares each token once in its own `Theme` global ([a theme](../how-to/theme.md)).

What a table cannot fill:

- the library's globals, `State`, `Saved` and script globals, which are refused;
- an `out` property, which is reported and skipped;
- the `atria` key, which belongs to the runtime: `[atria.lock.methods.<id>]` is the lock's ([`Lock`](library/Lock.md)), and a `Settings` property of that name is an error.

```toml
[theme]
accent = "#83a598"
font-size = 10.5
animation-duration = "150ms"
```

## Problems

Problems carry file, line and column and never stop loading:

- a missing file or table means defaults;
- a key with a wrong value (including a name that is not a variant of the enum) keeps its default and is reported, and so does a table's field;
- an unknown key, or an unknown field of a table, is ignored and reported;
- a key removed from the file goes back to its default, in a filled global too;
- a file that cannot be read or parsed applies nothing: defaults at startup, the last valid version on reload.

`atria check` reports settings problems as errors, although the running shell only logs them and falls back.
