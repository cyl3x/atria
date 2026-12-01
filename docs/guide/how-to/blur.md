# Blur behind a window

A translucent panel whose background the compositor blurs, opaque where it can't.

```slint
import { BlurArea, Layer, LayerWindow } from "@atria/lib.slint";

export component Panel inherits LayerWindow {
    namespace: "blur-panel";
    layer: Layer.top;
    anchors: { top: true };
    margins: { top: 40px };
    width: 360px;
    height: 120px;

    BlurArea {
        x: 12px;
        y: 12px;
        width: root.width - 24px;
        height: root.height - 24px;
        border-radius: 16px;
        background: #202020.transparentize(self.active ? 0.4 : 0);
        Text { text: @tr("hello"); color: white; }
    }
}
```

- **Follow the element:** a `BlurArea` is blurred wherever it is, in its shape and with its `border-radius`, frame by frame. A clipping ancestor (`clip: true`, a `Flickable`) cuts it, and the window does.
- **Draw translucent where blur works:** bind the background's alpha to `active`, as above. Blur needs the protocol `ext-background-effect-v1`; without it a translucent panel shows the windows behind it unblurred.
- **Blur only what is drawn:** an area over nothing blurs a patch nobody sees. Set `visible: false` on an area while its panel is faded out: `opacity` doesn't hide it.
- **In a popup:** a `BlurArea` in a `PopupWindow` asks for blur on the popup's own surface. Hyprland 0.57 doesn't blur popups, with `decoration:blur:popups` either; other compositors are untested.
- **Cost:** a window with no `BlurArea` pays nothing; one with areas looks for them before each frame it draws.

| Compositor | Blur |
|---|---|
| niri 26.04 and later | through the protocol |
| Hyprland 0.56 and later | through the protocol (0.54 and 0.55: none) |
| KWin 6.7, COSMIC epoch 1.3 | through the protocol |
| SwayFX | its own `layer_effects`, below |
| sway | none |

- **niri** blurs the wallpaper only by default ("xray"): windows behind the panel stay sharp. A layer rule `blur false` for the panel's namespace turns the blur off.
- **SwayFX** has no protocol; ask for the blur by namespace when the window is created, with `Sway` imported from `@atria/sway.slint`. `active` stays false there, so the panel is opaque unless the config decides otherwise:

```slint
// fragment: in the panel above
init => { Sway.run("layer_effects blur-panel blur enable; corner_radius 12"); }
```

Reference: [`BlurArea`](../reference/library/BlurArea.md), [`Sway`](../reference/library/Sway.md), [compositors](../compositors.md).
