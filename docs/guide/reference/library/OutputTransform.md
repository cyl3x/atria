# OutputTransform

An enum of the `@atria` library, declared in `outputs.slint`.

How an output is rotated and flipped, as `wl_output.transform`.

```slint
import { OutputTransform } from "@atria/outputs.slint";
```

## Values

- `normal`: Not rotated, not flipped.
- `rotated-90`: Rotated 90 degrees counter-clockwise.
- `rotated-180`: Rotated 180 degrees.
- `rotated-270`: Rotated 270 degrees counter-clockwise.
- `flipped`: Flipped around the vertical axis.
- `flipped-90`: Flipped, then rotated 90 degrees counter-clockwise.
- `flipped-180`: Flipped, then rotated 180 degrees.
- `flipped-270`: Flipped, then rotated 270 degrees counter-clockwise.
