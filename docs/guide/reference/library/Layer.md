# Layer

An enum of the `@atria` library, declared in `window.slint`.

The layer-shell layer a window lives on. `top` (the default) is above windows; `overlay` is above
fullscreen windows too; `bottom` and `background` are below windows.

```slint
import { Layer } from "@atria/lib.slint";
```

## Values

- `top`: Above windows (the default).
- `overlay`: Above fullscreen windows too.
- `bottom`: Below windows.
- `background`: Below windows and what they cover, as a wallpaper is.
