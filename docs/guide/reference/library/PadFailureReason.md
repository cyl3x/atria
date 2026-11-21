# PadFailureReason

An enum of the `@atria` library, declared in `pad.slint`.

Why desktop mode failed.

```slint
import { PadFailureReason } from "@atria/pad.slint";
```

## Values

- `failed`: Anything else, such as a connection that fails.
- `unavailable`: The service isn't running, or went away.
- `not-found`: What the call names isn't there.
- `not-allowed`: The call is refused: it isn't allowed now, or the service has no permission.
- `timed-out`: It didn't end in time.
- `invalid`: The call's arguments are no good.
- `not-supported`: The compositor lacks the virtual pointer protocol (`zwlr_virtual_pointer_v1`), the virtual keyboard protocol (`zwp_virtual_keyboard_v1`), or both.
