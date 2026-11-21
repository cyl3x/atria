# Keep a server or a watcher running while nothing is shown

To run servers, agents, watchers, IPC handlers and timers that have nothing to draw, put them in a `Logic` window:

```slint
import { Logic } from "@atria/lib.slint";
import { ClipboardHistory } from "@atria/clipboard.slint";
import { NotificationServer } from "@atria/notifications.slint";
import { Power, PowerBatteryAlert } from "@atria/power.slint";
import { PolkitAgent } from "@atria/polkit.slint";
import { TrayWatcher } from "@atria/tray.slint";

export component Servers inherits Logic {
    // servers and agents exist as long as the shell does
    NotificationServer { }
    TrayWatcher { }
    PolkitAgent { }
    ClipboardHistory { }
    PowerBatteryAlert { levels: [0.2, 0.1]; }

    // a watcher: reacts to a service whatever is shown
    callback power-battery-low(level: float);
    power-battery-low(level) => { debug("battery at", level); }

    // an IPC handler: `atria msg call restart-wifi`
    callback restart-wifi();
    restart-wifi => { }
}
```

**Adapting it**
- To keep a service working while no window shows, place its element here, or read its properties here: a hidden layer window counts nothing ([counting windows](../concepts.md#counting-windows), [logic windows](../concepts.md#logic-windows)).
- To react to a service, declare an event handler (`power-battery-low`) or a `changed` handler here.
- To answer `atria msg call`, declare a `callback` here ([a key binding](key-binding.md)).
- To run a timer, bind a `Timer` to `Surface.shown`, which is true here; for idle steps see [dim and lock when idle](idle.md).
- Export one `Logic` component with everything that runs without a window.

**Traps**
- Servers and agents belong here and nowhere else, like the other [elements for a `Logic` window](../reference/library/README.md#elements-for-a-logic-window): an `if` in a hidden layer window does not update ([`activity-outside-logic`](../lints.md#activity-outside-logic)).
- It has no placement, no `shown()` and no `hidden()`.

Reference: [`Logic`](../reference/library/Logic.md).
