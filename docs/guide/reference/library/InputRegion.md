# InputRegion

A component of the `@atria` library, declared in `window.slint`.

A rectangle of the window that takes pointer input when the window has
`pointer-input: PointerInput.regions`; it draws nothing and does nothing otherwise. Clicks
inside the regions reach the window, clicks outside reach what is under it.

The regions are read before every frame, so they follow their elements: one cut by a clipping
ancestor (`clip: true`, a `Flickable`) takes only the part in view, one that isn't `visible`
takes none, and the window cuts them all. The window takes no pointer until its first frame
after it is shown, nor while it fades out (`linger`). A window without an `InputRegion` pays
nothing.

```slint
import { InputRegion } from "@atria/lib.slint";
```

Inherits `Rectangle`.
