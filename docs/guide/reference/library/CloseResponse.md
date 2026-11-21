# CloseResponse

An enum of the `@atria` library, declared in `window.slint`.

What a `NormalWindow` does when the compositor asks it to close (the title bar's button,
`swaymsg kill`, a key binding), as its `close-requested` callback answers: `hide` (the default)
or `keep` it shown.

```slint
import { CloseResponse } from "@atria/lib.slint";
```

## Values

- `hide`: The window hides (the default).
- `keep`: The window stays shown.
