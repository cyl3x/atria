# Appearance

A global of the `@atria` library, declared in `appearance.slint`.

The system's appearance settings, from the freedesktop settings portal.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the settings portal can be asked; the properties keep their defaults while it can't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `color-scheme` | `in` | [`AppearanceColorScheme`](AppearanceColorScheme.md) | The colour scheme the user chose; `no-preference` before the portal answers and where it has none. |
| `dark` | `in` | `bool` | Whether the user prefers a dark appearance (`color-scheme` is `prefer-dark`): false for `no-preference`, so a config that wants a default says what it is. |

## Use

```slint
import { Appearance } from "@atria/appearance.slint";
```

Shown in `examples/features/appearance`, `examples/gnotria`, `examples/noctria`.

How-to: [Let the user set values and colours in `settings.toml`](../../how-to/theme.md).
