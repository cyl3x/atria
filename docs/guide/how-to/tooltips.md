# Tooltips

A hint under the pointer, as text or as content of your own.

```slint
import { ExclusiveZone, LayerWindow } from "@atria/lib.slint";

component Chip inherits Rectangle {
    in property <string> text;
    in property <string> hint;
    background: touch.has-hover ? #505050 : #303030;
    border-radius: 6px;
    Text { text: root.text; color: white; }
    touch := TouchArea { }
    // text
    if root.hint != "": Tooltip { text: @markdown("\{root.hint}"); }
    @children
}

export component Bar inherits LayerWindow {
    namespace: "bar";
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: #202020;

    HorizontalLayout {
        min-height: 30px;
        max-height: 30px;
        padding: 3px;
        spacing: 6pt;
        Chip { text: "plain"; hint: "A text tooltip"; }
        Chip {
            text: "custom";
            // content of your own, in your theme
            Tooltip {
                Rectangle {
                    background: #303030;
                    border-color: #505050;
                    border-width: 1px;
                    border-radius: 4px;
                    VerticalLayout {
                        padding: 6pt;
                        Text { text: "Custom content"; color: white; font-weight: 700; }
                        Text { text: "with its own layout"; color: #bbbbbb; font-size: 7.5pt; }
                    }
                }
            }
        }
    }
}
```

- **`Tooltip`** is Slint's element: put it in the element it describes.
- **Text.** `text` is styled text, written `@markdown("…")`.
- **Content.** Children give the tooltip a layout and a style of your own, drawn in your theme.
- **Order.** Place it after the element's `TouchArea`: what comes later in the tree gets the pointer first.
- **Conditional.** An `if` around it gives the elements that have a hint one and the rest none.
- **A popup the config opens itself** is a `PopupWindow` ([a dropdown](popup-menu.md)).

Reference: Slint's `Tooltip`, [`LayerWindow`](../reference/library/LayerWindow.md).
