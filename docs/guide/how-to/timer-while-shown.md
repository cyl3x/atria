# Ticking only while shown

Values that update at a rate while a window shows them, and cost nothing otherwise.

```slint
import { LayerWindow, Surface } from "@atria/lib.slint";
import { Clock } from "@atria/clock.slint";
import { Source, Sources } from "@atria/sources.slint";
import { System } from "@atria/system.slint";

export component Status inherits LayerWindow {
    namespace: "status";
    starts-hidden: true;
    background: #303030;

    // a property read at a rate: every reader sees it at the shortest interval asked
    property <float> now: Clock.now-every(1s);
    property <float> cpu: System.cpu-every(2s).total;
    // a command read again every ten seconds, while this window shows it
    property <Source> temperature: { command: "cat /sys/class/thermal/thermal_zone0/temp", interval: 10s };

    // the last resort: a Timer that runs only while the window is shown
    property <int> ticks;
    Timer {
        interval: 1s;
        running: Surface.shown;
        triggered => { root.ticks += 1; }
    }

    VerticalLayout {
        Text { text: Clock.format(root.now, "%H:%M:%S"); color: white; }
        Text { text: Math.round(root.cpu * 100) + " %"; color: white; }
        Text { text: Sources.output(root.temperature).text; color: white; }
        Text { text: "" + root.ticks; color: #bbbbbb; }
    }
}
```

- **A rate query** is `<property>-every(interval)`, returning the property's own type: `Clock.now-every(1s)`, `System.cpu-every(2s)`, `Media.position-every(1s)`, `System.memory-every(…)`. The service reads the property at least that often while the asking window counts; every reader of the property sees the shortest interval asked. `Clock.now` alone ticks on the minute. An interval under 100 ms reads every 100 ms.
- **A source** is a command or a file read at an interval (`Source.interval`, on whole multiples on the wall clock, so reads share wakeups with other timers), when a file changes (`watch`), or kept running with every printed line as the value (`follow`). The source runs while a counting window's binding calls `Sources.output(source)` ([running a command](commands.md)).
- **A `Timer` is the last resort,** for what is neither: bind `running` to `Surface.shown` so a hidden window's timer stops. [`timer-while-hidden`](../lints.md#timer-while-hidden) finds one that does not, and [`timer-restarted-while-stopped`](../lints.md#timer-restarted-while-stopped) a restart of a stopped one.
- **Hidden windows tick nothing.** A window that is hidden counts for nothing ([counting windows](../concepts.md#counting-windows)), so these queries stop with it, and a window that is shown again has the current value at once.
- **Animations** are not timers: an animation that settled costs nothing ([fading](fade-window.md)).

Reference: [`Clock`](../reference/library/Clock.md), [`System`](../reference/library/System.md), [`Sources`](../reference/library/Sources.md).
