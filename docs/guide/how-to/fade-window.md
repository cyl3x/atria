# A window that fades in and out

An overlay that animates when it is shown and hidden.

```slint
import { Appear, Layer, LayerWindow, Surface } from "@atria/lib.slint";

export component Banner inherits LayerWindow {
    namespace: "banner";
    layer: Layer.overlay;
    anchors: { top: true };
    starts-hidden: true;
    linger: 200ms;
    width: 260px;
    height: 80px;

    appear := Appear { }

    Rectangle {
        height: 56px;
        y: Surface.visible ? 12px : 0px;
        opacity: Surface.visible ? 1 : 0;
        animate y, opacity { duration: root.linger; easing: ease-out; }
        background: #303030;
        border-radius: 9pt;
        Text { text: @tr("hello"); color: white; }
        Rectangle {
            x: 4px;
            y: 4px;
            width: 8px;
            height: 8px;
            // a part that appears a frame after the window does
            opacity: appear.appeared ? 1 : 0;
            animate opacity { duration: 300ms; }
            background: red;
        }
    }
}
```

- **`linger` and `Surface.visible`:** animate from `Surface.visible` and set `linger` to the animation's length; what the window does while it lingers is in [animating a window](../window-behaviour.md#animating-a-window-in-and-out).
- **`Appear`** turns `appeared` true after the first frame that drew the element, which animates a new row a `for` adds, or content that shows while its window is hidden. Place it outside layouts: it has no size.

Reference: [`Surface`](../reference/library/Surface.md), [`Appear`](../reference/library/Appear.md).
