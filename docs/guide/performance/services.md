# Services and demand

A service works for what counting windows read, query and place ([counting windows](../concepts.md#counting-windows)). The rules here keep that work to what is on screen.

## Demand: only while shown

Put costly data in a window that starts hidden and read it there, and nothing costs while it is hidden.

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Audio } from "@atria/audio.slint";
import { Palette } from "std-widgets.slint";

export component Mixer inherits LayerWindow {
    namespace: "mixer";
    starts-hidden: true;

    // the volume of every application is read only while this window is shown and draws the list
    Rectangle {
        background: Palette.alternate-background;
        border-radius: 9pt;
        VerticalLayout {
            padding: 9pt;
            spacing: 6pt;
            for stream in Audio.streams: Text { text: stream.app; }
        }
    }
}
```

The traps:

- A read in an **always-shown** window (a bar) is demand all day. A bar that shows the CPU load polls it all day; that is what the bar shows, so it is honest, but it is the first place to look when idle cost is high (**Service demand** in `msg stats`).
- A **slow sensor** is read by itself no more often than every 15 s per device; select only the sensors you show (`dell_ddv/CPU`, not `*`).
- A `visible: false` child of a **layout** is still read ([concepts](../concepts.md#lifetime-by-reference-work-by-use)): use `if`.
- A `Timer` in a hidden window: bind `running` to `Surface.shown`.
- What must work while every layer window is hidden (a server, an agent, a watcher) goes in a `Logic` window, which always counts ([`Logic` windows](../concepts.md#logic-windows)).
- A hidden window's `changed` handlers and bindings run on every update, shown or not. Guard one that does work with `Surface.shown` ([hidden windows](../window-behaviour.md#hidden-windows)).

## Timers and polling

- **Do not poll what a global publishes.** `Audio.sink.volume` changes when the volume changes, and bindings that read it run then. A `Timer` that reads it every second only wakes the machine.
- **For a clock, use `Clock.now`,** which ticks on the minute. `Clock.now-every(1s)` ticks every second while a window shows seconds.
- **Query a rate where it is needed.** A rate-driven property such as `System.cpu` ticks at its default rate while read; `System.cpu-every(1s)` asks for more in the window that needs it, and windows join at the shortest interval.
- **Pause what only matters on screen:** `Timer { running: Surface.shown && root.animating; ... }`. A `Timer` runs while its window is hidden unless it is stopped ([`timer-while-hidden`](../lints.md#timer-while-hidden)).
- **Programs a config runs** have their own rules: [commands and scripts](commands-and-scripts.md). A `Source` with an `interval` is aligned to the wall clock, so its reads share wakeups with the clock and the services.

## `changed` chains

A `changed` callback forces its property to be evaluated eagerly, on every change, even if nothing reads it, and a callback that changes a property another `changed` watches can feed back with undefined results. Prefer a binding (`property <int> doubled: root.value * 2;`). A `changed` that stores one value is sometimes the only way to remember something (see [reserving space](../how-to/reserve-space.md)); never chain them.
