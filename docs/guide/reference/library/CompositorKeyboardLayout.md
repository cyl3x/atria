# CompositorKeyboardLayout

A struct of the `@atria` library, declared in `compositor.slint`.

A keyboard layout.

```slint
import { CompositorKeyboardLayout } from "@atria/compositor.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | What `Compositor.set-keyboard-layout` takes: the xkb layout in xkb's notation (`de`, `us(intl)`), the same on every compositor. Where xkb's registry doesn't know the layout (none installed, a custom layout), its name, so that it stays unique and not empty. |
| `name` | `string` | The human description: `German`, `English (US, intl., with dead keys)`; the `id` where there is none. |
