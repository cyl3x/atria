# CaptureRegion

A struct of the `@atria` library, declared in `capture.slint`.

A rectangle of pixels in the still, from its top left corner; the still's pixels, not logical
ones: at scale 2, twice the output's logical size.

```slint
import { CaptureRegion } from "@atria/capture.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `x` | `int` | The distance from the still's left edge, in the still's pixels. |
| `y` | `int` | The distance from the still's top edge, in the still's pixels. |
| `width` | `int` | The width, in the still's pixels. |
| `height` | `int` | The height, in the still's pixels. |
