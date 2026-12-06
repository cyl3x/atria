# Performance for config authors

A shell runs all day, so what it costs while you do nothing matters more than how fast it draws. atria is built to wake the machine zero times when nothing changes, to draw its first frame before the services have connected, and to keep memory flat. A config can keep those properties or lose them. This page says what costs, how to see it, and what to do instead. The budgets, the procedure and the benchmark's numbers are in [docs/performance.md](../performance.md).

## Measure first

The shell has its own meters, so no profiler is needed.

```sh
atria msg stats              # the running shell, once
atria msg stats --watch      # again every second, with each service's cost per second
atria msg stats --sample 60  # audit: a minute of rates, and what is over the idle budgets
atria msg stats --json       # for scripts
atria check --stats          # a config that is not running: no display needed
```

`msg stats` prints these sections: the process and its memory, CPU by thread, what the last config load cost, the windows (those that start hidden apart), what they read, query and place (**Demand**), the services, what counting windows use of each (**Service demand**), what each service cost, what the programs the config runs cost (**Helpers**: runs, lines printed and CPU of a `Source` command, a script, `Exec.run`), and the caches. An excerpt:

```text
Windows   HEAP, RSS: what creating the window and its GL context added
  NAMESPACE  KIND  OUTPUT      STATE  SIZE         HEAP       RSS  FRAMES    MEAN      MAX  LAST MIN
  bar        Bar   HEADLESS-1  shown  1920x39  +23.5 MB  +10.8 MB       3  6.7 ms  16.2 ms         3

Demand   what the windows read, query and place of the services
  WINDOW          DEMAND
  bar@HEADLESS-1  Compositor.workspaces

Service demand   what the counting windows read, query and place of each service, and which windows
  GLOBAL      DEMAND      BY
  Compositor  workspaces  bar@HEADLESS-1
```

What to read in it:

- **Idle stays idle.** Run `msg stats --watch` and touch nothing. CPU and context switches under **Process** must not climb, and the frames of the last minute of each window stay at a handful. A window that keeps drawing while nothing visibly changes is repainting for no reason: look for an animation or a `Timer` that never stops.
- **Heap and RSS per window** are what creating that window added. This is the number to look at when a config has many windows.
- **Updates of a service** that climb while nothing changes are a service publishing the same state: report it.
- **Service costs.** Polls and their time are the service's own code on the services thread; jobs are its blocking reads and writes with CPU (kernel time included) and wall time; the UI apply time is the UI thread's work applying its updates to your windows. A service whose numbers grow while nothing is shown is the one to look at: [troubleshooting](troubleshooting.md#a-high-idle-cost) finds it.
- **Demand and Service demand** show what counting windows read, query and place. An empty list means no costly read runs. `atria msg why <Global>` says the same for one service, with the work items that run.
- **Config** (compile time, components, items, bindings, repeaters) is the size of what the config compiled to. Memory grows with it, per window instance.

`check --stats` prints the config block and a heap and RSS row per window kind, measured on the software renderer, so it tells which window is heavy before the config is installed. It does not include the OpenGL cost a running shell adds, so the real number is larger.

## What costs

A dropdown that opens empty and fills in later jumps: [reserve its space](how-to/reserve-space.md).

### Windows

Every window instance is a Wayland surface with its own renderer state and its own copy of every global. A hidden window gives its GPU state back and keeps its tree, so several windows are fine: give each thing you show its own window, and do not multiplex panels in one host window to save memory. A `per-output` window multiplies by the number of outputs, and a window that starts hidden costs its tree from the start whether or not it is ever shown. `atria check --stats` reports the number for each window of a config.

- Use `pointer-input: PointerInput.regions` with `InputRegion` elements to let clicks through a large transparent window.
- Make a rarely used panel `starts-hidden: true` rather than always shown, and think twice about a window that exists only for a rare feature.
- Watch what a hidden window's `changed` handlers do. A service update is applied once, however many windows there are, so a hidden window costs nothing to feed; but its `changed` handlers and bindings run on every update, shown or not. Guard one that does work with `Surface.shown` ([hidden windows](window-behaviour.md#hidden-windows)).
- A window with `key-navigation` costs nothing while no key is pressed. A press walks the window's elements once.

### The renderer

Windows draw with the software renderer: a shell redraws small regions, which it rasterises without a GPU context, driver threads or GPU memory per window. On a full shell config that is about 60 MB less memory and half the CPU, with better frame tails ([decision 0044](../decisions/0044-software-renderer-by-default.md)).

Try `--renderer gpu` for a full-screen animation at 4K, such as a lock screen's fade, and for `transform-rotation` and `transform-scale`, which the software renderer does not draw. Compare the frame times in `msg stats` before and after.

### Start-up

The config compiles at every start. The shell shows the bar first and compiles the rest after its first frame when `shell.slint` only re-exports its windows, one `export { Name } from "file.slint";` per file, and the windows that wait set `starts-hidden: true`, bind `shown-while`, or inherit `Logic`, in their own component (not through a base component or a binding). Then only the files the always-shown windows import are compiled before the first frame. A lock window is never deferred, and a config that defines its windows in `shell.slint` itself compiles everything first. [`examples/features/startup`](../../examples/features/startup/shell.slint) is the layout ([decision 0022](../decisions/0022-compile-pipeline.md)).

### Popups

A `PopupWindow` is a surface that is created each time it opens, with a small one-time cost the first time one opens. That is fine for a menu a user opens a few times an hour. Do not use a popup for something on screen all day, and keep its content cheap, since it is rebuilt on every open. What a popup reads counts while it is open and drops when it closes.

### Images and icons

`Icons.icon(name, size)`, `Icons.app-icon(app-id, size)` and `Icons.notification-icon(…)` are queries: the image is empty until it arrives, decoded away from the UI thread, and the binding runs again by itself when it does. Request the size you draw: an icon looked up at 16 px and drawn at 16 px is crisp up to twice that.

`Images.cover(path, width, height)` and `Images.contain(path, width, height)` load a PNG or JPEG from a file (an absolute path or `~/`, never a URL) at the size you request, off the UI thread and one decode at a time. Request what you draw: a picture is 4 bytes a pixel (33 MB for a 4K output), and the renderer and the allocator keep more than the pixels while it is shown. A full-screen wallpaper on large outputs costs the most memory of any single picture ([a wallpaper](how-to/wallpaper.md)).

### `for` and `ListView`

A plain `for` builds a component for every row at once, visible or not. A `ListView` builds only the visible rows. Use `for` for short lists (workspaces, a handful of devices) and `ListView` for long ones (notification history, the application list, the clipboard); [`for-long`](lints.md#for-long) finds the long ones.

Keep the work per row independent of the number of rows: do not count or search the whole list from inside a row's component. That is quadratic: a notification panel whose components looped over the whole list made a list of 100 entries take seconds to show a first frame. Notifications carry `group-index` and `group-size` for this reason: read them instead of counting.

### Counting with `Lists`

Slint cannot count, filter or sort a list, so a count with an invisible repeater that adds a one-pixel row per entry costs a component per row. `Lists` does it as a function call on the list:

```slint
import { Lists, LayerWindow } from "@atria/lib.slint";
import { Notifications } from "@atria/notifications.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";

    Text {
        text: @tr("{} critical", Lists.count-notification(Notifications.notifications, [Lists.equals("urgency", "critical")]));
    }
}
```

Use [`Lists`](lists.md) for counts, filters, finds, sorts and distinct values.

### Timers and polling

- **Do not poll what a global publishes.** `Audio.sink.volume` changes when the volume changes, and bindings that read it run then. A `Timer` that reads it every second only wakes the machine.
- **For a clock, use `Clock.now`,** which ticks on the minute. `Clock.now-every(1s)` ticks every second while a window shows seconds.
- **Query a rate where it is needed.** A rate-driven property such as `System.cpu` ticks at its default rate while read; `System.cpu-every(1s)` asks for more in the window that needs it, and windows join at the shortest interval.
- **For the output of a command,** use a [`Source`](how-to/commands.md) with an `interval`. Sources are aligned to the wall clock, so their reads share wakeups with the clock and the services. For a program that keeps running or answers queries, a [script global](script-services.md) runs only while a counting window uses it; every line it prints wakes the UI thread, so keep the rate low.
- **Pause what only matters on screen:** `Timer { running: Surface.shown && root.animating; ... }`. A `Timer` runs while its window is hidden unless it is stopped ([`timer-while-hidden`](lints.md#timer-while-hidden)).
- **Animations draw every frame** while they run. Keep them short, and never loop one forever in a bar; what each frame costs is under [animations](#animations).

### Animations

While anything in a window moves, the window draws every frame (the GPU renderer all of it, the software renderer the changed region), and every binding whose inputs changed runs again.

- **A binding that reads `animation-tick()` runs whole on every frame.** Move what doesn't change into a property of its own, which runs once: a raindrop's random offset, a `sin` of constants.
- **A `Timer` that moves something marks the window changed on every tick,** also while what it moves rests. Stop it for the rest, and step at the rate the motion needs: every 60 ms for a scrolling title, not every frame.
- **With the GPU renderer, cache what moves as one and what stays:** `cache-rendering-hint: true` draws an element and its children once into a layer and reuses it until they change. Use it on rotated or scaled text, which is otherwise tessellated again every frame, on a row that scrolls as a whole, and on the static neighbours of an animation, one layer per group, not per item. Leave it off an element whose size changes every frame: its layer is redrawn and costs more than drawing it directly. The software renderer ignores the hint.
- **A picture costs its full size,** transparent pixels included. Crop one that is mostly transparent to its opaque parts.
- **A large panel can exist only while shown:** `if Surface.shown: Panel { }` drops its tree while the window is hidden.

`msg stats` counts each window's frames: a window that draws while nothing on it visibly moves is the place to start.

### `changed` chains

A `changed` callback forces its property to be evaluated eagerly, on every change, even if nothing reads it, and a callback that changes a property another `changed` watches can feed back with undefined results. Prefer a binding (`property <int> doubled: root.value * 2;`). A `changed` that stores one value is sometimes the only way to remember something (see [reserving space](how-to/reserve-space.md)); never chain them.

### Opacity and clip nesting

Each level of `opacity` or `clip` nesting adds a render pass, so nested ones multiply. Keep them flat: fade the one element that fades, and do not wrap a whole panel in several clipping rectangles for rounded corners when the frame already rounds.

Animate `x`, `y`, `opacity` and colours. Animating `width` or `height` runs the layout on every frame ([`size-animated`](lints.md#size-animated)).

### Binding loops

A repeated child that sizes itself from its parent while the parent sizes itself from its children is a binding loop, and so is `a: b + 1px; b: a + 1px;`. Slint refuses these at compile time, and `atria check` reports them with the loop spelled out:

```text
error: The binding for the property 'a' is part of a binding loop (root.a -> root.b -> root.a)
 --> shell.slint:4:26
  |
4 |     property <length> a: root.b + 1px;
  |                          ^^^^^^^^^^^^^
5 |     property <length> b: root.a + 1px;
  |                          ------------- 'b' is part of the binding loop reported for 'a' at line 4
```

Break the loop by deciding which side owns the size: give the child a fixed or `preferred` size, or size the parent from a number the child does not read.

## Demand: only while shown

A service works for what counting windows read, query and place ([counting windows](concepts.md#counting-windows)). Use that: put costly data in a window that starts hidden and read it there, and nothing costs while it is hidden.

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
- A **slow sensor** is read less often by itself ([troubleshooting](troubleshooting.md#a-high-idle-cost)); select only the sensors you show (`dell_ddv/CPU`, not `*`).
- A `visible: false` child of a **layout** is still read ([concepts](concepts.md#lifetime-by-reference-work-by-use)): use `if`.
- A `Timer` in a hidden window: bind `running` to `Surface.shown`.
- What must work while every layer window is hidden (a server, an agent, a watcher) goes in a `Logic` window, which always counts ([`Logic` windows](concepts.md#logic-windows)).

## A checklist

- `atria check --deny-warnings` passes: the [lints](lints.md) find most of the above (a timer in a hidden window, `animate width`, a `for` over a long list).
- `check --stats` shows no window you do not need.
- `msg stats --watch` on an idle desktop: no CPU, no climbing switches, frames of the last minute near zero.
- `msg stats --sample 60` on an idle desktop lists no suspects.
- **Demand** lists only what the shown windows really display.
- No `Timer` polls what a global publishes.
- Counts and filters use `Lists`; long lists use `ListView`.
- Opacity, clip and `changed` are used where nothing else does the job.

If idle cost is still high, [troubleshooting](troubleshooting.md#a-high-idle-cost) goes through it.
