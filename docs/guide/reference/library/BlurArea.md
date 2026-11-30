# BlurArea

A component of the `@atria` library, declared in `window.slint`.

A rectangle behind which the compositor blurs the window's background, in its shape: wherever
the element is, however it moves and whatever clips it, with its `border-radius` and the
per-corner radii. Draw it, or an element over it, translucent, so that the blur shows.
A compositor that can't blur leaves the background as it is: bind the translucency to `active`
to stay readable there. Blur needs the protocol `ext-background-effect-v1`, which Hyprland,
niri, KWin and COSMIC implement and sway doesn't.

The blur follows the element before every frame: it is cut by the elements that clip it
(`clip: true`, a `Flickable`), left out while the element or an ancestor isn't `visible`, and
clamped to the window. It doesn't follow `opacity`: an element faded out blurs until it is
`visible: false` or removed. A window without a `BlurArea` pays nothing. In a `PopupWindow` the
area asks for blur on the popup's own surface, which not every compositor blurs.

```slint
import { BlurArea } from "@atria/lib.slint";
```

Inherits `Rectangle`.

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `active` | `out` | `bool` | `BlurAreas.active` | Whether the compositor can blur the window's background. |
