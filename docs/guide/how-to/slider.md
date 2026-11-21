# A slider bound to a service

A slider whose value is the service's, moved by a press, a drag, the wheel or an accessible increment.

```slint
import { LayerWindow, SliderArea } from "@atria/lib.slint";
import { Backlight } from "@atria/backlight.slint";

export component BrightnessBar inherits LayerWindow {
    namespace: "brightness";
    anchors: { top: true };
    background: #303030;
    width: 240px;
    height: 24px;

    slider := SliderArea {
        accessible-label: "brightness";
        // bound to the service, never assigned: it changes when the service answers
        value: Backlight.screen.brightness;
        enabled: Backlight.has-screen;
        step: 0.05;
        moved(value) => { Backlight.set-brightness(Backlight.screen.id, value); }

        // what to draw is the config's: beneath the input, from `shown-value`
        Rectangle { background: #505050; border-radius: 4px; }
        Rectangle {
            width: parent.width * slider.shown-value;
            background: slider.has-hover ? #a8c5d5 : #83a598;
            border-radius: 4px;
        }
    }
}
```

- **`SliderArea`** turns input into a value from 0 to `maximum` (1 by default) and draws nothing: what it contains is drawn beneath its input. It never assigns its own `value`, so `value` stays bound to the service and changes when the service answers.
- **`moved(value)`** carries what the person asked for. Call the service's absolute action with it (`set-brightness`, `set-volume`); a delta would drift when the service clamps or answers late.
- **`shown-value`** is the pointer's value while dragging and `value` otherwise, so the drawing does not lag behind the answer. `has-hover` and `pressed` are outputs for the look.
- **`maximum`** is the top of the range: `1.5` for a volume that goes to 150 %. A `value` above it steps down by one `step` instead of jumping.
- **`enabled: false`** for a meter or a player that cannot seek: it asks for nothing, and [key navigation](key-navigation.md) skips it.
- **`orientation`** is `Orientation.horizontal` or `vertical` (bottom to top); `step` is one wheel notch or one accessible increment (0.05 by default); `mouse-cursor` is the cursor over it.
- **Keys** stay the config's: it takes no keyboard focus. With `key-navigation: true` on the window, Left and Right step a slider.
- **Set `accessible-label`** on it.

Reference: [`SliderArea`](../reference/library/SliderArea.md). A volume in a list: [a mixer](mixer.md).
