# Override a setting for a while

To turn on do-not-disturb for an hour, or hold a power profile or a tint until released, take a lease: the setting goes back when it ends.

```slint
import { LayerWindow, Logic } from "@atria/lib.slint";
import { Clock } from "@atria/clock.slint";
import { Notifications } from "@atria/notifications.slint";
import { Power } from "@atria/power.slint";
import { Strings } from "@atria/strings.slint";
import { GammaLease } from "@atria/gamma.slint";

export global State {
    in-out property <bool> night;
}

// a lease on the gamma lasts while the element exists: it goes in `Logic`
export component Lights inherits Logic {
    if State.night: GammaLease { temperature: 4000; brightness: 0.8; }
}

export component Overrides inherits LayerWindow {
    namespace: "overrides";
    starts-hidden: true;
    background: #303030;

    VerticalLayout {
        padding: 6pt;
        Text {
            text: Notifications.do-not-disturb-leased ? @tr("do not disturb, {} left", Strings.duration(Clock.remaining(Notifications.do-not-disturb-lease-end))) : @tr("do not disturb for an hour");
            color: white;
            TouchArea {
                clicked => {
                    if Notifications.do-not-disturb-leased {
                        Notifications.release-do-not-disturb();
                    } else {
                        Notifications.lease-do-not-disturb(true, 3600s);
                    }
                }
            }
        }
        Text {
            text: Power.profile-leased ? @tr("performance until released") : @tr("performance while I play");
            color: white;
            TouchArea {
                clicked => {
                    if Power.profile-leased { Power.release-profile(); } else { Power.lease-profile("performance", 0ms); }
                }
            }
        }
        Text { text: State.night ? @tr("night light on") : @tr("night light off"); color: white; TouchArea { clicked => { State.night = !State.night; } } }
    }
}
```

**Adapting it**
- To override for a time, call `Notifications.lease-do-not-disturb(enabled, duration)` or `Power.lease-profile(profile, duration)`; a duration of `0ms` is until released, and Slint has no `h` unit: an hour is `3600s`.
- To end it now, call `release-do-not-disturb()` or `release-profile()`.
- To show it, read `…-leased` and, for a countdown, `Strings.duration(Clock.remaining(…-lease-end))` while `has-…-lease-end` (`Notifications.do-not-disturb-lease-end`, `Power.profile-lease-end`).
- To tint every output, place `GammaLease { temperature, brightness }` in a `Logic` window while it should last ([dim and lock when idle](idle.md)); `Gamma.set-all` and `reset-all` are for the run of the shell.

**Traps**
- A `Notifications.set-do-not-disturb` or `Power.set-profile` meanwhile ends the lease and wins. A `Gamma` `set-…` does not end a `GammaLease`: the lease shows over it.
- Prefer a lease to a `set-…` for a temporary change: a `set` the config forgets to undo stays, and a lease cannot be forgotten.

Reference: [`Power`](../reference/library/Power.md), [`Notifications`](../reference/library/Notifications.md), [`Gamma`](../reference/library/Gamma.md), [`GammaLease`](../reference/library/GammaLease.md).
