# CaptureKind

An enum of the `@atria` library, declared in `capture.slint`.

What a capture is of.

```slint
import { CaptureKind } from "@atria/capture.slint";
```

## Values

- `output`: All of an output; the target's `name` is the output's name, such as `DP-1`.
- `toplevel`: One window; the target's `id` is a window's `id`, as `Capture.windows` and `Compositor.windows` have it.
