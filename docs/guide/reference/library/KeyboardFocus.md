# KeyboardFocus

An enum of the `@atria` library, declared in `window.slint`.

Which keyboard input a window takes: `none` (the default), all of it while shown (`exclusive`,
as a switcher needs), or when the user clicks it or the compositor focuses it (`on-click`).

```slint
import { KeyboardFocus } from "@atria/lib.slint";
```

## Values

- `none`: The window takes no keyboard input (the default).
- `exclusive`: The window takes all of it while shown, as a switcher needs.
- `on-click`: The window takes it when the user clicks it or the compositor focuses it.
