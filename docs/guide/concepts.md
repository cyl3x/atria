# Concepts

The ideas behind an atria config. Read this page after [getting started](getting-started.md) and [Slint for shells](slint-for-shells.md). Every complete snippet here is a whole `shell.slint` that `atria check --deny-warnings` accepts; a snippet that starts with `// fragment` is a piece of one. Properties, callbacks and values are in the [reference](reference/library/README.md), and the [how-to pages](how-to/README.md) show the shortest form of common jobs.

- [About atria's design](#about-atrias-design)
- [The config directory](#the-config-directory)
- [Windows](#windows)
- [The five verbs](#the-five-verbs)
- [Counting windows](#counting-windows)
- [Lifetime by reference, work by use](#lifetime-by-reference-work-by-use)
- [`Logic` windows](#logic-windows)
- [Globals are per window](#globals-are-per-window)
- [`State`, `Saved` and `Settings`](#state-saved-and-settings)
- [Script globals](#script-globals)
- [Availability](#availability)
- [Styling](#styling)

## About atria's design

Four choices shape the rest.

- **One process.** The UI runs on the main thread and every service on one runtime thread beside it so the first frame waits for no daemon ([decision 0001](../decisions/0001-one-process-three-threads.md)).
- **Services work on demand.** A shell runs all day, so a service nobody looks at must cost nothing: it works only for what a shown window uses ([counting windows](#counting-windows), [decision 0014](../decisions/0014-lifetime-by-reference-work-by-use.md)).
- **No style.** The library offers what carries behaviour (windows, services, sliders, focus) and draws nothing of its own, so it does not date and does not clash with a config's look ([styling](#styling), [decision 0018](../decisions/0018-building-blocks-not-style.md)).
- **The runtime owns windows.** It holds a window's lifecycle, so a config states durations and conditions and writes no timers or visibility flags ([windows](#windows), [decision 0019](../decisions/0019-window-lifecycle-by-runtime.md)).

## The config directory

A config is one directory of Slint files, so it stays in one language: the windows are the components `shell.slint` exports, and the settings are typed by the config's own declarations, with no second manifest to keep in step ([decision 0021](../decisions/0021-settings-toml-fills-globals.md)). `shell.slint` is its entry point. `shell.slint` is its entry point, and it imports other `.slint` files next to it. The runtime reads it from `--config DIR`, or from `$XDG_CONFIG_HOME/atria` (`~/.config/atria`) when no option is given, at start and on `atria msg reload`. With `--hot` it also reloads when a file in the directory changes.

```text
~/.config/atria/
├── shell.slint      the entry point: exports the windows
├── bar.slint        any file split off
└── settings.toml    optional: fills the config's own globals
```

The windows are the components `shell.slint` exports that inherit a window kind of the library. To keep one in its own file, export it from `shell.slint`:

```slint
// fragment: shell.slint
export { Bar } from "bar.slint";
```

Everything the shell offers comes from the `@atria` library. The window kinds, `Shell`, `Surface`, `Ipc`, `Keyboard`, `Lists`, `ClickArea` and `SliderArea` come from `@atria/lib.slint`. Each service has a global in a file of its own (`Audio` from `@atria/audio.slint`, `Compositor` from `@atria/compositor.slint`), and a config parses only the files it imports. The library has no style: colours, text and frames belong to the config ([styling](#styling)). Slint's own widgets are available as well (`import { ComboBox } from "std-widgets.slint";`).

## Windows

A window says where it appears through its own properties, and the runtime shows, hides and animates it ([decision 0019](../decisions/0019-window-lifecycle-by-runtime.md)). A window is an exported component that inherits one of four kinds:

| Kind | Is |
|---|---|
| `LayerWindow` | a Wayland layer surface: bars, panels, overlays, docks |
| `NormalWindow` | an ordinary application window the compositor places and frames |
| `LockWindow` | what shows while the session is locked |
| `Logic` | no surface at all: a place for servers, agents and watchers ([`Logic` windows](#logic-windows)) |

A window is placed with its own properties:

```slint
import { ExclusiveZone, KeyboardFocus, Layer, LayerWindow } from "@atria/lib.slint";
import { Palette } from "std-widgets.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    per-output: true;
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: Palette.background;

    HorizontalLayout {
        padding: 9pt;
        Text { text: "a bar on every output"; }
    }
}

export component Panel inherits LayerWindow {
    namespace: "panel";
    starts-hidden: true;
    layer: Layer.overlay;
    keyboard-focus: KeyboardFocus.on-click;

    Rectangle {
        background: Palette.alternate-background;
        border-radius: 9pt;
        VerticalLayout {
            padding: 9pt;
            spacing: 6pt;
            Text { text: "shown by `atria msg toggle panel`"; }
        }
    }
}
```

- **Size.** A window is as large as its content, which is why the content sits in a layout; the sizing rules are in the [`LayerWindow` reference](reference/library/LayerWindow.md).
- **Each property** (`namespace`, `per-output`, `starts-hidden`, `layer`, `anchors`, …) is described in the [`LayerWindow` reference](reference/library/LayerWindow.md); the runtime's rules for hiding, showing and the lifecycle are in [windows in detail](window-behaviour.md).
- **While the session is locked,** only a `LockWindow` gets input of any kind: keys, the pointer, a controller and popups reach nothing else ([a lock screen](how-to/lock-screen.md)).

## The five verbs

A service learns what work to do from how a config uses it, so a config says what it needs in five ways and nothing else. Several mechanisms for one thing are hard to learn and easy to get wrong ([decision 0015](../decisions/0015-five-verbs-read-ask-call-place-handle.md)).

| Verb | What | Example |
|---|---|---|
| read | a property: reading it observes it | `System.cpu`, `Audio.sink.volume` |
| query | a pure callback with arguments: calling it observes it with them | `Network.traffic(device-id)`, `System.cpu-every(1s)` |
| call | an action, from a handler | `Audio.set-volume(id, value)` |
| place | an element that acts while it exists | `ClipboardHistory {}`, `NotificationServer {}` |
| handle | an event, as a typed callback of a window | `callback audio-sink-changed(volume: float, muted: bool);` |

```slint
import { ClickArea, LayerWindow, Logic } from "@atria/lib.slint";
import { Audio } from "@atria/audio.slint";
import { Network, NetworkTraffic } from "@atria/network.slint";
import { NotificationServer } from "@atria/notifications.slint";
import { System } from "@atria/system.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";

    // handle: the runtime calls this when the default output's volume changes
    callback audio-sink-changed(volume: float, muted: bool);
    audio-sink-changed(volume, muted) => { debug("volume", volume); }

    // query: the answer to this call arrives later, so the binding runs again then
    property <NetworkTraffic> traffic: Network.traffic("wlan0");

    HorizontalLayout {
        // read: `Audio.sink` while `Audio.has-sink`
        Text { text: Audio.has-sink ? @tr("{} %", Math.round(Audio.sink.volume * 100)) : @tr("no sound"); }
        // rate query: the same value as `System.cpu`, at least every second while this window shows it
        Text { text: @tr("{} % cpu", Math.round(System.cpu-every(1s).total * 100)); }
        Text { text: @tr("{} B/s", root.traffic.rx-bytes-per-second); }
        Rectangle {
            // call: a handler acts, absolute and by id
            ClickArea { clicked => { Audio.set-muted(Audio.sink.id, !Audio.sink.muted); } }
        }
    }
}

// place: a notification server exists while this element does, in a `Logic` window
export component Servers inherits Logic {
    NotificationServer { }
}
```

- **Reading is observing.** A service works for what a counting window reads. A property needs no declaration of demand: the read is the declaration.
- **A binding reads a query, a handler calls an action, and anything can watch its attempt.** An action starts an effect once, from a handler: a binding may run again at any time, so it can't. Its **attempt** is read with the pure callback `<action>-attempt(target)`: `idle`, `waiting` (the service is away), `busy`, `done` or `failed` with a typed reason. Any window, key binding and `atria msg` sees the same one, and the config holds nothing for it ([attempts](how-to/attempts.md)).
- **Functions compute, queries observe.** A `pure function` or a text function such as `Clock.format(time, pattern)` computes at once from its arguments. A query is a pure callback with arguments whose service keeps work going for those arguments: it returns a value now, and the answer replaces it later, so the binding runs again. A query that can be pending or fail has a `<query>-attempt` that says which: "not yet" and "an empty answer" look alike without it.
- **Rate queries.** A property driven by a rate has `<property>-every(interval)`, which returns the property's own type: `System.cpu` reads at its default rate, `System.cpu-every(1s)` at one second. Windows join at the shortest interval asked of a property.
- **A query after a short-circuit asks nothing.** A binding asks only the queries it evaluates: in `locked || Idle.idle-for(120s)` the call is skipped while `locked`, and the service doesn't watch the timeout then. The same holds for `&&` and a branch of `?:`; write the call first where the timeout must be watched either way.
- **Queries belong in bindings, not in handlers.** A handler runs once and ends, so the service hears nothing of a query made there and the answer is the pending value ([`query-in-handler`](lints.md#query-in-handler) finds it; [binding and assignment](slint-for-shells.md#binding-and-assignment) shows the way out). Slint enforces the other half: an action (an impure callback) in a binding is a compile error.
- **Placed elements count where their window counts.** A server or an agent is placed in a `Logic` window ([`activity-outside-logic`](lints.md#activity-outside-logic)), and [`activity-missing`](lints.md#activity-missing) says when a list stays empty because no window places one ([logic without a window](how-to/logic-without-a-window.md)).
- **Handle events as window callbacks.** An event is a callback named `<global>-<event>` that a window declares and implements; the runtime calls it. It is not an IPC handler, and `atria msg call` doesn't list it. [`event-unknown`](lints.md#event-unknown) and [`event-signature`](lints.md#event-signature) check the names and the argument types.

`atria msg why <Global>` says whether the service behind a global runs and which windows read, query and place what of it (its output and the IPC field call a query an "ask").

**Terms.** One word for each, across the guide:

| Term | Means |
|---|---|
| global | a Slint singleton of the library (`Audio`) or of the config (`Theme`): what a config reads and calls. Every window has its own copy ([globals are per window](#globals-are-per-window)). |
| service | what works behind a library global (PipeWire, NetworkManager, the compositor's IPC): it runs only for what a counting window uses |
| counting window | a window whose reads, queries and placed elements make services work ([counting windows](#counting-windows)) |
| query | a pure callback with arguments whose service keeps work going for them ([`query-in-handler`](lints.md#query-in-handler) is the lint that finds one in a handler) |
| attempt | how the latest call of an action on its target went; a query that can be pending or fail has an attempt of the same shape |
| placed element | an element you place in a counting window that acts while it exists: a server, an agent, a lease, a probe. The lints call it an activity (`activity-missing`). |
| script global, script service | a global of your own declared with `script`, and the program the runtime runs for it ([script globals](#script-globals)) |

## Counting windows

Services work for what is in use, and a window nobody sees is not in use, so a hidden panel costs no scan or polling ([decision 0014](../decisions/0014-lifetime-by-reference-work-by-use.md)). A counting window is a window whose reads, queries and placed elements make services work:

- **While the session is unlocked:** every shown window, and every `Logic` window.
- **While the session is locked:** every lock window, and every `Logic` window. What a `Logic` window holds, such as a server, an agent or a watcher, outlives a lock.

A hidden window counts only while a call or an action holds it:

- **A call** counts the window's reads until its handler is done, so a key binding that opens a switcher finds the list current.
- **An action** keeps its window counting until its service is quiet, so a screenshot tool can hide after `Capture.save` and still hear `saved`.

Without them the first call finds a stale list and the window that hid hears nothing back ([decision 0041](../decisions/0041-a-call-or-an-action-counts-its-window.md)). The waits are in [windows in detail](window-behaviour.md#a-call-or-an-action-holds-a-hidden-window).

A window that lingers after a hide is still shown, so it still counts.

The generated library files carry a short header that points here. A property documented "kept current only while a counting window reads it" costs nothing while no counting window reads it.

## Lifetime by reference, work by use

Importing a global must not start a service for good, yet some must outlive their readers. Two things differ for a service: whether it exists, and whether it does its costly work ([decision 0014](../decisions/0014-lifetime-by-reference-work-by-use.md)).

- **Lifetime by reference.** A service runs while a loaded window definition references its global: in a binding, a handler, an alias, or through a global of the config's own whose code does. Importing a global that nothing uses starts nothing. A service also runs while the runtime needs it: the lock, whenever the config has a `LockWindow`, and the compositor backend that says which output has the focus.
- **Work by use.** A service's work runs only while a counting window reads, queries or places something of it. A Wi-Fi scan, a traffic sample or a CPU poll stops when the window that shows it hides, and starts again when it shows. At rest, with nothing shown, the cost is zero.
- **A reload keeps what the new config still uses.** The runtime holds the demand of the windows being replaced until the new windows have drawn their first frame, so a service the new config still references never stops: bus names are not lost and a tray does not register again.

A hidden window has a tree, a copy of every global and nothing on the GPU: it gives its renderer state back when it hides and builds it again before the first frame of a show. It keeps `changed` handlers and bindings running ([windows in detail](window-behaviour.md#hidden-windows) has the guard). What a hidden window reads does not count, so something that must keep working while no window shows is placed or read in a `Logic` window.

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Network } from "@atria/network.slint";
import { Palette } from "std-widgets.slint";

export component NetworkPanel inherits LayerWindow {
    namespace: "network-panel";
    starts-hidden: true;

    // the service scans while this window is shown, and stops when it is hidden
    Rectangle {
        background: Palette.alternate-background;
        border-radius: 9pt;
        VerticalLayout {
            padding: 9pt;
            spacing: 6pt;
            for access-point in Network.access-points: Text { text: access-point.ssid; }
        }
    }
}
```

A bar is always shown, so what it reads is read all day: [performance](performance.md) says where costly data goes. An element hidden with `visible: false` inside a layout still reads, because a layout measures its children; an element that shows costly data only sometimes is an `if` ([slint for shells](slint-for-shells.md#for-and-if)).

## `Logic` windows

Some work has no window to belong to, and a layer window is the wrong owner: an `if` in a hidden one does not update, so a server placed there would stop when it hides ([decision 0016](../decisions/0016-activities-in-logic-windows.md)). A `Logic` window has no surface and nothing to draw; the runtime creates it with the config, keeps it until the config reloads, and counts it always. It holds:

- **Servers and agents,** and the other [elements that belong in a `Logic` window](reference/library/README.md#elements-for-a-logic-window).
- **Watchers:** `changed` handlers that react to a service, timers, idle steps.
- **IPC handlers:** `callback` declarations that `atria msg call` reaches.

```slint
import { Logic } from "@atria/lib.slint";
import { Power, PowerChargeState } from "@atria/power.slint";
import { PowerBatteryAlert } from "@atria/power.slint";

export component Watchers inherits Logic {
    property <bool> charging: Power.summary.state == PowerChargeState.charging;
    changed charging => { debug("charging", root.charging); }

    PowerBatteryAlert { levels: [0.2, 0.1]; }
    callback power-battery-low(level: float);
    power-battery-low(level) => { debug("battery low", level); }
}
```

How the runtime updates a `Logic` window, and what it lacks, is in the [`Logic` reference](reference/library/Logic.md).

## Globals are per window

Slint keeps a copy of every global in each window. Converting and setting every update into every copy would cost more with each window, so a service fills one value and every copy is linked to it ([decision 0017](../decisions/0017-linked-globals-and-shared-state.md)).

- **Library globals look the same everywhere.** A service fills one common value and every window's copy is linked to it, so `Audio.sink.volume` is the same in the bar and in a panel, and an update costs the same however many windows exist.
- **Your own globals are separate copies.** `export global Store { in-out property <bool> open; }` holds one value per window; the bar on one output and the bar on another each have theirs, and a panel never sees the bar's. What windows share goes in `State` ([shared state](how-to/shared-state.md)).
- **A reload creates every window anew.** A window that starts hidden and was shown is hidden again, unless its `shown-while` still holds. A reload that does not compile changes nothing: the windows keep running, and the error, with file and line, is the answer of `atria msg reload`.

## `State`, `Saved` and `Settings`

The same link that shares a service's value shares a config's own `State` and `Saved`, and `Settings` is filled from a file, so the config works with no file at all ([decision 0017](../decisions/0017-linked-globals-and-shared-state.md), [0021](../decisions/0021-settings-toml-fills-globals.md)). Three globals of the config get special treatment by name. Each can live in any file that `shell.slint` imports, as `export global`.

| Global | Shared by windows | Kept across reload | Kept across restart | Filled from |
|---|---|---|---|---|
| `State` | yes | yes | no | the config's code |
| `Saved` | yes | yes | yes, in `$XDG_STATE_HOME/atria/saved.json` | the config's code |
| `Settings` | no | re-read | the file | `settings.toml` |

```slint
import { ExclusiveZone, LayerWindow } from "@atria/lib.slint";

export global State {
    in-out property <int> clicks;
}

export global Saved {
    in-out property <[string]> pinned;
}

export component Bar inherits LayerWindow {
    namespace: "bar";
    per-output: true;
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;

    // `own` is this window's copy, so each bar counts alone; `State.clicks` is shared by all of them
    property <int> own;

    HorizontalLayout {
        padding: 6pt;
        spacing: 6pt;
        Text { text: @tr("all bars: {}", State.clicks); }
        Text { text: @tr("this bar: {}", root.own); }
        Text { text: @tr("{} pinned", Saved.pinned.length); }
    }
    TouchArea {
        accessible-role: button;
        accessible-label: "count";
        clicked => {
            State.clicks += 1;
            root.own += 1;
        }
    }
}
```

- **One value in every window.** A write to `State` or `Saved` is visible in all windows at once. The runtime matches a property by name after a reload and keeps its value while the type still fits. They hold values the code sets (`State.clicks += 1`), not bindings.
- **The init rule.** The link to the shared value is made before a window's `init`. An `init` that reads `State.open` reads the kept value; an `init` that assigns one overwrites it, for every window and on every reload, so a default belongs in the global's declaration ([shared state](how-to/shared-state.md)).
- **`Saved`** is written once, within a second of a change.
- **`settings.toml`** fills the config's own globals by name, and the `atria` key is the only one the runtime owns, so no other name is taken from the config. [The settings reference](reference/settings.md) has which keys fill what, the conversion of each type and what happens to a wrong value.

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Palette } from "std-widgets.slint";

export global Settings {
    in property <string> terminal: "foot";
    in property <[string]> pinned: ["firefox"];
}

export global Theme {
    in property <color> accent: #83a598;
    in property <length> radius: 9pt;
    in property <duration> fade: 120ms;
}

export component Launcher inherits LayerWindow {
    namespace: "launcher";

    VerticalLayout {
        Text { text: @tr("terminal: {}", Settings.terminal); color: Theme.accent; }
        for app in Settings.pinned: Text { text: app; }
    }
}
```

```toml
# settings.toml
terminal = "alacritty"
pinned = ["firefox", "thunderbird"]

[theme]
accent = "#61afef"
radius = 6          # points
fade = "1.5s"       # "120ms" and 150 (milliseconds) are taken as well
```

A reload refills every filled global, and a key removed from the file goes back to the default. A file that does not parse leaves the defaults at startup and the last values on reload.

## Script globals

Most services need no Rust: a small one is a program that prints lines ([decision 0018](../decisions/0018-building-blocks-not-style.md)). A global of your own that declares `out property <[string]> script` is filled by such a program. It follows the rule of every service: the program runs only while a counting window reads, queries or calls something of it, and reads from a `Logic` window count. [Script services](script-services.md) has the protocol.

## Availability

A shell must start on a machine that lacks a backend, so a missing one is a state, not an error. A service whose backend can be absent (PipeWire not running, no NetworkManager, no compositor protocol) says so: `available` is false, lists are empty and values are at their defaults. `availability` is a `ServiceAvailability`: `available`, or the reason, which a config maps to its own words with `@tr`.

The values and what each means are on the [`ServiceAvailability`](reference/library/ServiceAvailability.md) page. `msg stats` and `msg status` print the reasons in words (`not supported` for `not-supported`).

```slint
import { LayerWindow, ServiceAvailability } from "@atria/lib.slint";
import { Audio } from "@atria/audio.slint";
import { Palette } from "std-widgets.slint";

export component Volume inherits LayerWindow {
    namespace: "volume";

    Text {
        text: Audio.availability == ServiceAvailability.not-running ? @tr("audio is off")
            : !Audio.available ? @tr("audio unavailable")
            : Audio.has-sink ? @tr("{} %", Math.round(Audio.sink.volume * 100))
            : @tr("no output");
        color: Audio.available ? Palette.foreground : Palette.foreground.transparentize(0.4);
    }
}
```

A service restarts on its own with backoff; a binding that reads `available` is all a config needs. An optional value comes with a flag the same way: `has-sink` says whether `sink` means anything. A global with nothing to be absent from (`Clock`, `Lists`) has no `available`. Windows render at once with empty state and values arrive as services connect, so write bindings that look right while a list is empty or a `has-…` flag is false.

## Styling

The library has no style: no theme, no styled text or frames. A style is the shell's choice and anything styled can be written in Slint, so a config owns how it looks ([decision 0018](../decisions/0018-building-blocks-not-style.md)).

- **A `Theme` global of your own** holds the colours, sizes and font the windows read, so a change is made in one place. The [tutorial](tutorial/README.md) builds one.
- **Filled from `settings.toml`,** the same global follows the file ([`State`, `Saved` and `Settings`](#state-saved-and-settings)); `programs.atria.settings.theme` of the NixOS and home-manager modules writes it.
- **Windows set their own font and background,** or inherit them from a base component of yours (the example shell's `ShellWindow` in [`examples/gnotria/widgets.slint`](../../examples/gnotria/widgets.slint)).
- **A small config can use Slint's `Palette`** (`import { Palette } from "std-widgets.slint";`), which follows the system's light or dark scheme. The feature configs in [`examples/features`](../../examples/features/) use it.
- **A styled kit is a widget pack:** a set of Slint files a config imports.

## Next

- [Windows in detail](window-behaviour.md), [lists](lists.md), [script services](script-services.md) and [compositors](compositors.md).
- The [how-to pages](how-to/README.md), one per job.
- [Performance for config authors](performance.md) and [troubleshooting](troubleshooting.md).
- The decisions behind this page: [lifetime and work](../decisions/0014-lifetime-by-reference-work-by-use.md), [the five verbs](../decisions/0015-five-verbs-read-ask-call-place-handle.md), [activities in `Logic` windows](../decisions/0016-activities-in-logic-windows.md), [linked globals](../decisions/0017-linked-globals-and-shared-state.md) and [`settings.toml`](../decisions/0021-settings-toml-fills-globals.md).
