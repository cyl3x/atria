# A list from a service

Rows of a service's list, with the unavailable and empty states.

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Bluetooth } from "@atria/bluetooth.slint";
import { ListView } from "std-widgets.slint";

export component Devices inherits LayerWindow {
    namespace: "devices";
    starts-hidden: true;
    background: #303030;
    width: 280px;
    height: 240px;

    // the three states of a list: unavailable, empty, rows
    if !Bluetooth.available: Text { text: @tr("Bluetooth unavailable"); color: gray; }
    if Bluetooth.available && Bluetooth.devices.length == 0: Text { text: @tr("no devices"); color: gray; }
    // only the visible rows are built
    ListView {
        for device in Bluetooth.devices: Text {
            text: device.alias;
            color: white;
            height: 24px;
        }
    }
}
```

- **Every list is empty while the service is unavailable.** Show the reason: map `availability` to your own words with `@tr` ([the values](../reference/library/ServiceAvailability.md)).
- **`ListView`** builds only the visible rows. A `for` outside a `ListView` builds a row for every entry, shown or not: [`for-long`](../lints.md#for-long) warns for a list that can be long.
- **Rows have an `id`,** unique in the list and stable while the thing exists, and the runtime keeps lists as models changed in place, so a `for` keeps the components of the rows that remain. Actions take the id, never an index.
- **Order** is in each list's reference page; the ids are what a config can rely on.
- **Optional values** are `has-x` beside `x`: show `x` only while `has-x`.
- **Slow fields** (a decoded icon, a frame) fill in later with `has-…` false until then, and the size known up front.
- **Counting, filtering and finding** are [`Lists`](../lists.md), not a copy a service publishes.
- **A list from a command or a file** is [a script service](../script-services.md).

Reference: [`Bluetooth`](../reference/library/Bluetooth.md), [`Lists`](../reference/library/Lists.md), [`ServiceAvailability`](../reference/library/ServiceAvailability.md).
