# Reserving space for data that arrives late

A dropdown that opens with an empty list and fills in a second later (Wi-Fi networks after a scan, Bluetooth devices after discovery) jumps: it opens small, then grows and pushes everything below it. Reserve the space it used last time until the data is there.

1. Remember the height the content ended with, in a property of the window.
2. While the data is not ready, add a spacer *below* the content of `max(0, last - natural)`, where `natural` is the content's own height. The window then opens at the height it ended with.
3. When the data is ready, the spacer is 0 and the content has taken its place.

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Network } from "@atria/network.slint";
import { Palette } from "std-widgets.slint";

export component WifiPanel inherits LayerWindow {
    namespace: "wifi-panel";
    starts-hidden: true;
    anchors: { top: true, right: true };

    // the list is ready once the first scan has found something
    property <bool> ready: Network.access-points.length > 0;
    // the tallest the list has been; the window keeps it while it is hidden
    property <length> last-height;
    property <length> natural: list.preferred-height;
    changed natural => {
        if root.ready {
            root.last-height = root.natural;
        }
    }

    Rectangle {
        background: Palette.alternate-background;
        border-radius: 9pt;
        VerticalLayout {
            padding: 9pt;
            spacing: 6pt;
            VerticalLayout {
                list := VerticalLayout {
                    Text { text: "Wi-Fi"; }
                    for access-point in Network.access-points: Text { text: access-point.ssid; }
                }
                // below the content: it only fills the gap the missing rows leave
                Rectangle {
                    min-height: root.ready ? 0px : max(0px, root.last-height - root.natural);
                }
            }
        }
    }
}
```

The first time the panel opens there is nothing to remember and it grows once, then never again. While the data is ready, `last-height` follows the list, so the next opening reserves what the list had at the end, not its maximum. The one `changed` callback writes a property nothing else watches, which is what [`changed` chains](../performance/services.md#changed-chains) allow.

Reference: [`Network`](../reference/library/Network.md), [`LayerWindow`](../reference/library/LayerWindow.md); see also [lists and memory](../performance/lists-and-memory.md).
