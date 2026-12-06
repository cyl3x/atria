# Dim and lock when idle

Dim the screen after two minutes, lock it after ten, and do neither while something keeps the screen awake.

```slint
import { Logic } from "@atria/lib.slint";
import { GammaLease } from "@atria/gamma.slint";
import { Idle, IdleInhibitorServer } from "@atria/idle.slint";
import { Lock } from "@atria/lock.slint";

export component IdleSteps inherits Logic {
    // dim after two minutes, lock after ten, neither while something inhibits idle (a video playing)
    property <bool> idle-dim: Idle.idle-for(120s);
    property <bool> idle-lock: Idle.idle-for(600s);

    // programs that call org.freedesktop.ScreenSaver.Inhibit are heard while this exists
    IdleInhibitorServer { }

    // the dim lasts while the lease element exists, and the gamma goes back when it ends
    if root.idle-dim: GammaLease { temperature: 6500; brightness: 0.4; }

    changed idle-lock => {
        if root.idle-lock { Lock.lock(); }
    }
}
```

- **`Idle.idle-for(timeout)`** is true from `timeout` after the last keyboard or pointer input until the next input, by the compositor's idle notification (`ext-idle-notify-v1`), so nothing polls. It is false until the compositor reports, while anything inhibits idle, and where the protocol is missing (`Idle.available` is false and `availability` `not-supported`). It is a query: the answer arrives later and the binding runs again then.
- **`Idle.inhibited`** is true while a program holds an inhibitor (a player calling `org.freedesktop.ScreenSaver.Inhibit`, a logind lock for `idle`); `Idle.inhibitors` lists who and why. A window with `inhibit-idle: true` keeps the screen awake while it is shown.
- **`IdleInhibitorServer {}`** serves `org.freedesktop.ScreenSaver` while the element exists; without it a player's `Inhibit` fails and only logind's locks count (`Idle.inhibitors-available` says whether the inhibitors can be listed). Another program that owns the name leaves `Idle.serving` false.
- **`GammaLease { temperature, brightness }`** tints every output (kelvin 1000 to 10000, brightness 0.1 to 1) while the element exists, also while every bar is hidden, and puts back what it changed when it goes ([a temporary override](leases.md)). It needs `wlr-gamma-control` (`Gamma.available` is false and `availability` `not-supported` without).
- **`Lock.lock()`** from the `changed` handler locks the session ([a lock screen](lock-screen.md)).
- **Why `Logic`.** What reads `Idle` must outlive the bars and panels: a hidden window counts nothing ([counting windows](../concepts.md#counting-windows)), and a lease element belongs in a `Logic` window.

## Keep the screen awake while every window hides

A 1x1 transparent window that takes no pointer input and is always shown holds the inhibitor; bind `inhibit-idle` to the config's switch.

```slint
import { LayerWindow, PointerInput } from "@atria/lib.slint";

export global KeepAwake {
    in-out property <bool> on: true;
}

export component KeepAwakeWindow inherits LayerWindow {
    namespace: "keep-awake";
    anchors: { bottom: true, right: true };
    pointer-input: PointerInput.none;
    inhibit-idle: KeepAwake.on;
    width: 1px;
    height: 1px;
    background: transparent;
}
```

Sway holds from the window's first frame. Hyprland holds only when the switch turns on after the window is shown; niri is untested.

Reference: [`Idle`](../reference/library/Idle.md), [`Gamma`](../reference/library/Gamma.md).
