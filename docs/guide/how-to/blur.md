# Blur behind a window

A translucent panel whose background the compositor blurs, opaque where it can't.

```slint
import { Layer, LayerWindow } from "@atria/lib.slint";

export component Panel inherits LayerWindow {
    namespace: "blur-panel";
    layer: Layer.top;
    anchors: { top: true };
    margins: { top: 40px };
    width: 360px;
    height: 120px;
    blur-regions: [{ x: card.x, y: card.y, width: card.width, height: card.height, radius: card.border-radius }];

    card := Rectangle {
        x: 12px;
        y: 12px;
        width: root.width - 24px;
        height: root.height - 24px;
        border-radius: 16px;
        background: #202020.transparentize(root.blur-active ? 0.4 : 0);
        Text { text: @tr("hello"); color: white; }
    }
}
```

- **Follow the element:** `blur-regions` bound to a moving element's geometry moves with it, frame by frame.
- **Draw translucent where blur works:** bind the background's alpha to `blur-active`, as above. Blur needs the protocol `ext-background-effect-v1`; without it a translucent panel shows the windows behind it unblurred.
- **Blur only what is drawn:** a region over nothing blurs a patch nobody sees. Give each panel its own region, and none while it is faded out.

| Compositor | Blur |
|---|---|
| niri 26.04 and later | through the protocol |
| Hyprland 0.56 and later | through the protocol (0.54 and 0.55: none) |
| KWin 6.7, COSMIC epoch 1.3 | through the protocol |
| SwayFX | its own `layer_effects`, below |
| sway | none |

- **niri** blurs the wallpaper only by default ("xray"): windows behind the panel stay sharp. A layer rule `blur false` for the panel's namespace turns the blur off.
- **SwayFX** has no protocol; ask for the blur by namespace when the window is created, with `Sway` imported from `@atria/lib.slint`. `blur-active` stays false there, so the panel is opaque unless the config decides otherwise:

```slint
// fragment: in the panel above
init => { Sway.run("layer_effects blur-panel blur enable; corner_radius 12"); }
```

Reference: [`LayerWindow`](../reference/library/LayerWindow.md), [`BlurRegion`](../reference/library/BlurRegion.md), [`Sway`](../reference/library/Sway.md), [compositors](../compositors.md).
