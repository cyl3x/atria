# CaptureFailureReason

An enum of the `@atria` library, declared in `capture.slint`.

Why `Capture.capture-attempt`, `save-attempt` or `copy-attempt` has failed.

```slint
import { CaptureFailureReason } from "@atria/capture.slint";
```

## Values

- `failed`: It didn't work, and the service doesn't say why: the still was dropped before it came, a newer capture of its name took its place, or a newer `copy` took the clipboard first.
- `unavailable`: The service isn't running, or went away meanwhile.
- `not-found`: The output or window to capture isn't there, or went away meanwhile.
- `not-allowed`: The call is refused: it isn't allowed now, or the service has no permission.
- `timed-out`: The compositor didn't answer in time.
- `invalid`: The call's arguments are no good.
- `not-supported`: The compositor or the frame can't do it: no capture protocol for the target, no readable format, no memory for the frame.
- `compositor`: The compositor failed the capture.
- `write`: The file couldn't be written, the picture couldn't be encoded, or the clipboard couldn't take it.
- `not-ready`: There is no still to save or copy yet, or a newer one is on its way.
