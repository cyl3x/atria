# Migration

The breaking changes of each release, newest first, and the edit each needs; everything else is in the release notes. Until 1.0 a change to the public interface lands without a transition period ([ADR 0006](docs/decisions/0006-public-interface-promise.md)); `atria check` points at every line that no longer compiles.

## Unreleased

### `Sketch` canvases are names

`SketchCanvas` is gone: a canvas is a string. `Sketch.canvas` is a `string` (`"desktop"` until `set-canvas` names another), `set-canvas` and `clear` take one, and `Sketch.tiles` takes the canvas first, so a window shows any canvas whatever is edited. `Sketch.annotated` is a function, `Sketch.annotated(canvas)`. `Sketch.discard(canvas)` drops a canvas with its history; `clear` stays an undoable step.

```slint
// before
Sketch.set-canvas(SketchCanvas.board);
if Sketch.canvas == SketchCanvas.board: Rectangle { }
for tile in Sketch.tiles(Screen.x, Screen.y, Screen.width, Screen.height): Image { }
shown-while: Sketch.annotated;
// after
Sketch.set-canvas("board");
if Sketch.canvas == "board": Rectangle { }
for tile in Sketch.tiles(Sketch.canvas, Screen.x, Screen.y, Screen.width, Screen.height): Image { }
shown-while: Sketch.annotated("desktop");
```

A config that borrowed the board for a temporary drawing takes a canvas of its own and ends it with `Sketch.discard`.

### `Capture` keeps stills by name

`Capture.still`, `has-still`, `still-width` and `still-height` are gone, and every action names its still. `capture(name, target)` takes the still under `name`; `still(name)` is the picture (an empty one until it exists), and `still(name).width` and `.height` are its size. `save(name, path)`, `save-region(name, path, region)`, `copy(name)`, `copy-region(name, region)` and `discard(name)` take the name first. Regions stay in the still's pixels.

```slint
// before
Capture.capture({ kind: CaptureKind.output, id: Screen.name });
if Capture.has-still: Image { source: Capture.still; }
Capture.save-region(path, region);
// after
Capture.capture("shot", { kind: CaptureKind.output, id: Screen.name });
if Capture.still("shot").width > 0: Image { source: Capture.still("shot"); }
Capture.save-region("shot", path, region);
```

A freeze of every output at once is one name per output, `"freeze-" + Screen.name`, in place of a `Capture.preview` at the output's full size.

## 0.4.0

### `Clock.date` rolls days over

A day outside the month counts on into the neighbouring months, as a month outside 1 to 12 counts into the neighbouring years: `Clock.date(2026, 1, 0)` is 31 December 2025 and `Clock.date(2026, 2, 31)` is 3 March; both were clamped to the month. A config that relied on the clamping takes `Math.min(day, Clock.days-in-month(year, month))`.

## 0.3.0

### `atria check` prints like a compiler

The default output shows the source line of each finding, with the rule as a code for a lint, a note for why and a help for the fix; the one-line form is `--format short`, and `--format json` prints one document on stdout for tools. A tool that reads the old lines runs `atria check --format short`, which puts the severity after the place for every finding (`shell.slint:7:5: error: …`) and counts columns in characters, in every source. Paths print relative to the config directory in `atria check` (human and short), `atria report`, the running shell's log, the error window and the reply of `atria msg reload`; a tool that read them joins them with the directory, which `--format json` and `Checked.dir` give absolute. `--deny-warnings` fails on any warning, Slint's and the re-export conflict included, not only a lint's. Messages are reworded: a script that matches one by text changes with it.

For Rust: `Checked.dir` is the directory checked, absolute and without `.` and `..`; `Diagnostic::short(&checked.dir)` is the one-line form (it was `atria::check::line`); `atria::check::text::{human, json}` (feature `cli`) print as `atria check` does, for a custom shell's own `check`; `Diagnostic` has `labels` and `notes`, and builders `Diagnostic::error` and `warning`; `Place` has `end_line` and `end_column`; `ShellWindow::set_settings` takes the settings path and returns `Vec<Diagnostic>`.

### `allow-unused` warns about a stale allow

A `// atria: allow(<rule>)` that names no rule, or silences nothing where it sits, is now a warning, which fails `--deny-warnings`. Remove the allow.

### `bound-assigned` finds a property a component assigns itself

A `CheckBox`, `Switch`, `Slider` or a component of the config's own that assigns its own `in-out` property in a handler, bound by its instance to a value that follows other properties (`checked: root.store;`), now warns, which fails `--deny-warnings`: the first click removes the binding. Bind with `<=>` (`checked <=> root.store;`) and drop the handler that copied the value back.

### `NotificationServer.max-banners` defaults to 10

It was 0, no limit. A config that wants every banner shown sets `max-banners: 0`; a 0 joined with a 10 from another window gives 10.

### `Shell::check` returns diagnostics, the lints included

`Checked.lines` is `Checked.diagnostics`, a `Vec<atria_core::Diagnostic>`; `Diagnostic::short(dir)` prints one as the line `atria check --format short` does. `Shell::check` ends with the lints, each with its rule in `code`, so drop the `Shell::lint` call; `Lint` is gone.

## 0.2.0

### Logical pixels are `length`, and `Tray` takes the window's coordinates

`Output` (`x`, `y`, `width`, `height`), `CompositorWindow` and `CompositorWorkspace` (`x`, `y`, `width`, `height`), `SwayWindow` (same), `Outputs.set-position(id, x, y)` and `Tray.activate`, `secondary-activate` and `context-menu` (`x`, `y`) are `length`, as `Screen` is. Physical pixels (`OutputMode`, `CaptureRegion`, `Capture.still-width`) stay `int`. The compiler names every site.

| Before | After |
|---|---|
| `x: window.x * root.scale * 1px;` | `x: window.x * root.scale;` |
| `width: output.width * 1px;` | `width: output.width;` |
| `text: "" + output.width;` | `text: "" + output.width / 1px;` |
| `window.x / max(workspace.width, 1)` | `window.x / max(workspace.width, 1px)` |
| `Outputs.set-position(id, 100, 0)` | `Outputs.set-position(id, 100px, 0px)` |
| `Tray.activate(id, self.absolute-position.x / 1px, self.absolute-position.y / 1px)` | `Tray.activate(id, self.absolute-position.x, self.absolute-position.y)` |

`Tray`'s `x` and `y` are a point of the calling window, as `absolute-position` gives it; the runtime adds the window's place on its output (a layer window's anchors and margins, centered along an axis it isn't anchored to; any other window counts from the output's top left) and the output's place in the layout. The runtime knows neither where the compositor puts a normal window nor another window's exclusive zone, so a point from those is off by that; a call from a `PopupWindow` is also off by the popup's place in its window, since `absolute-position` stops at popups. A tray that passed `0, 0` passes `0px, 0px`.

### PAM's `notices` are newest first

`Lock.notices`, `Greetd.notices` and `Polkit.request.notices` list the newest notice first, as the library's other logs do; they were oldest first. Nothing fails to compile and `atria check` stays quiet. Look for `notices[notices.length - 1]` (now `notices[0]`), `notices.length - n + index` (the last `n`: now `notices[index]`, newest on top), a filter whose last row is taken (now `Lists.find-pam-notice(notices, [Lists.equals("error", "true")])`), and `for notice in …` logs, which now show the newest on top. `LockMethod.message` is unchanged.

```slint
// fragment: before
property <string> latest: Polkit.request.notices.length > 0 ? Polkit.request.notices[Polkit.request.notices.length - 1].text : "";
```

```slint
// fragment: after
property <string> latest: Polkit.request.notices.length > 0 ? Polkit.request.notices[0].text : "";
```

### `Lock.retry-in` and `Outputs.confirm-timeout` became moments

`Lock.retry-in` was the wait left when the state was published, and a binding on it never counted down. `Lock.has-retry-end` and `Lock.retry-end` give the moment answers are taken again, and `Outputs.confirm-end` the moment the confirmation of `confirming` runs out (0 otherwise), both as seconds since the Unix epoch like `Clock.now`. The new `Clock.remaining(end)` is the time left, in whole seconds and never below 0; while a window asks it, the clock ticks on each second of `end` and stops at it. `Lock.retry-in > 0ms` is `Lock.has-retry-end`.

```slint
// fragment: before
text: Lock.retry-in > 0ms ? @tr("try again in {} s", Math.round(Lock.retry-in / 1s)) : "";
```

```slint
// fragment: after
text: Lock.has-retry-end ? @tr("try again in {}", Strings.duration(Clock.remaining(Lock.retry-end))) : "";
```

### `HyprlandSpecialWorkspace.monitor` became `output` and `shown`, `PadKey.prev` became `previous`

`HyprlandSpecialWorkspace.monitor` is `output`, as every other field that names an output, and the row has `shown`, the `shown` that `Hyprland.set-special-shown` sets. `output` is still empty while the workspace is hidden. The `PadKey` variant `prev` is `previous`, as `Media` has it; a config that compares `key == PadKey.prev` or writes the name `"prev"` for the key changes it.

```slint
// fragment: before
text: special.monitor == "" ? "hidden" : special.monitor;
if key == PadKey.prev { }
```

```slint
// fragment: after
text: special.shown ? special.output : "hidden";
if key == PadKey.previous { }
```

### `Toplevels` and `Workspaces` became part of `Compositor` and `Capture`

`Toplevels`, `Workspaces` and their structs `Toplevel` and `Workspace` are gone, with `toplevels.slint` and `workspaces.slint`. A bar or a switcher reads `Compositor.windows` and `Compositor.workspaces`; where no IPC compositor (sway, Hyprland, niri) answers, the protocols serve `Compositor`, with `workspace-id` empty, no geometry and no keyboard layouts. The windows a screen-share chooser lists are `Capture.windows` (`CaptureWindow`: `id`, `app-id`, `title`), the windows a capture can target.

| Before | After |
|---|---|
| `Toplevels.toplevels[i].activated` | `Compositor.windows[i].focused` |
| `Toplevels.toplevels[i].minimized` | `Compositor.windows[i].minimized` (new; false on sway, Hyprland and niri) |
| `Toplevels.activate(id)`, `close(id)` | `Compositor.activate(id)`, `Compositor.close(id)` |
| `Toplevels.set-minimized(id, on)` | `Compositor.set-minimized(id, on)` (new; does nothing on sway, Hyprland and niri) |
| `Toplevels.toplevels` in a chooser | `Capture.windows` |
| `Workspaces.workspaces[i].active` | `Compositor.workspaces[i].visible` |
| `Workspaces.activate(id)` | `Compositor.activate-workspace(id)` |
| `Lists.filter-toplevel(Toplevels.toplevels, …)` | `Lists.filter-compositor-window(Compositor.windows, …)` |
| `Lists.filter-workspace(Workspaces.workspaces, …)` | `Lists.filter-compositor-workspace(Compositor.workspaces, …)` |

`Toplevel.maximized` and `controllable` have no replacement. `Toplevels` listed every window the protocols knew; `Compositor.windows` leaves out what the compositor's own IPC hides or doesn't give: sway's scratchpad windows, windows on Hyprland's hidden special workspaces, and niri's windows that have no workspace yet. `Workspaces` listed what `ext-workspace` announces, hidden ones excluded now; on sway, Hyprland and niri `Compositor.workspaces` is the compositor's own list. A window's `id` in `Compositor.windows` is the identifier a capture takes where the compositor gives one; niri's and sway before 1.11's aren't, so a chooser reads `Capture.windows`.

```slint
// fragment: before
import { Toplevels } from "@atria/toplevels.slint";
for window in Toplevels.toplevels: Text { text: window.title; }
```

```slint
// fragment: after
import { Compositor } from "@atria/compositor.slint";
for window in Compositor.windows: Text { text: window.title; }
```

### `Pad.set-grabbed` became the element `PadGrab`

`Pad.set-grabbed(grabbed)` is gone. The controllers are grabbed while a counting window places a `PadGrab { }`, never while the session is locked, and are given back when the last one goes. A reload with the element placed grabs again. Replace the call that mirrored a condition with the element under that condition, in a window that counts while the condition holds (a `Logic` window, or a window shown for as long).

```slint
// fragment: before
changed modal => { Pad.set-grabbed(root.modal); }
```

```slint
// fragment: after
if root.modal: PadGrab { }
```

### `Outputs.heads` became `Outputs.outputs`, and the `Sway` output list went

`Outputs.heads` is `Outputs.outputs` and `OutputHead` is `Output`; its `Lists` callbacks are `count-output`, `filter-output` and so on. `Sway.outputs`, `SwayOutput` and `SwayMode` are gone: read `Outputs` (make, model, scale, mode) and `Compositor.workspaces` (focus, the workspace shown). Turning screens on and off stays the compositor's: `Sway.run("output * power off")`.

```slint
// fragment: before
for head in Outputs.heads: Text { text: head.id; }
```

```slint
// fragment: after
for output in Outputs.outputs: Text { text: output.id; }
```

### `LockNotice`, `GreetdNotice` and `PolkitNotice` became `PamNotice`

The three structs, each `{ error, text }`, are one: `PamNotice`, which `Lock.notices`, the `message` of a `LockMethod`, `Greetd.notices` and `Polkit.request.notices` hold. Import it from `@atria/lib.slint`; the list functions are `Lists.filter-pam-notice` and its siblings (`count-`, `find-`, `sort-`, `distinct-`, `aggregate-`) in place of the three sets. One component can now take the notices of any of the three.

```slint
// fragment: before
import { Lock, LockNotice } from "@atria/lock.slint";
property <[int]> errors: Lists.filter-lock-notice(Lock.notices, [Lists.equals("error", "true")]);
```

```slint
// fragment: after
import { PamNotice } from "@atria/lib.slint";
import { Lock } from "@atria/lock.slint";
property <[int]> errors: Lists.filter-pam-notice(Lock.notices, [Lists.equals("error", "true")]);
```

### `Network.secret-requests` became `secret-request` and `queued-secret-requests`

The secret requests of NetworkManager queue as Polkit's and Pinentry's do. `Network.secret-requests` (a list) is gone: `Network.has-secret-request` and `Network.secret-request` are the oldest request that waits, and `Network.queued-secret-requests` is how many wait behind it. The oldest is shown first. When the shown request is answered or cancelled, the next moves up. `answer-secret-request` and `cancel-secret-request` are unchanged. Replace `secret-requests.length > 0` with `has-secret-request` and `secret-requests[0]` with `secret-request`.

```slint
// fragment: before
shown-while: Network.secret-requests.length > 0;
text: Network.secret-requests[0].connection.name;
```

```slint
// fragment: after
shown-while: Network.has-secret-request;
text: Network.secret-request.connection.name;
```

### `AudioProfiles` became part of `Audio`

`AudioProfiles` is gone, with its `audioprofiles.slint` file. The sound cards are `Audio.cards` and the switch is `Audio.set-profile(card-id, profile-id)`; the struct `AudioProfileCard` is `AudioCard`, and `AudioProfile` and its fields are unchanged. `AudioProfiles.available` and `availability` are `Audio`'s. The `Lists` callbacks of the card struct are `count-audio-card`, `filter-audio-card` and the like. Cards are still followed only while a window reads `Audio.cards`.

```slint
// fragment: before
import { AudioProfiles } from "@atria/audioprofiles.slint";
for card in AudioProfiles.cards: Text { text: card.description; }
```

```slint
// fragment: after
import { Audio } from "@atria/audio.slint";
for card in Audio.cards: Text { text: card.description; }
```

### `ATRIA_RENDERER` and `ATRIA_INPUT_METHOD` refuse unknown values

Both are flags now, `--renderer <software|gpu>` and `--input-method <off|touch|always>`, which read the variable when the flag is not given; an empty variable counts as unset. A value outside the list stops the shell at its start, with an error naming the variable (`ATRIA_RENDERER=GPU isn't one of software, gpu`); other `atria` commands, such as `atria msg`, ignore it. Before, any other value meant software and off. Fix a typo in the variable (`ATRIA_RENDERER=GPU` is `gpu`), or unset it. The values the NixOS and home-manager modules set are unchanged. `atria report` takes `--renderer` too and reports what it resolved.

### `Sources.user-dirs` became `User.dirs`

`Sources.user-dirs` and the `SourceUserDirs` struct are gone. The folders are `User.dirs` (the struct is `UserDirs`), beside who the user is: `User.id` (the login), `User.name` (the full name, else the login), `User.has-avatar` and `User.avatar` (the picture in AccountsService's icons directory, else `~/.face`). The machine's name is `System.host-name`. A config no longer needs `id`, `getent` or `/proc/sys/kernel/hostname` through `Sources.output` for these, and the `~/.face` path goes. `User` has no `available`: nothing can be absent.

```slint
// fragment: before
import { Sources } from "@atria/sources.slint";
property <string> pictures: Sources.user-dirs.pictures;
```

```slint
// fragment: after
import { User } from "@atria/user.slint";
property <string> pictures: User.dirs.pictures;
property <string> who: User.name + "@" + System.host-name;
```

### `Cursor` became `KeyNavigation`

The global that says where the keyboard cursor of `key-navigation: true` is, is `KeyNavigation`, as the window's property is. Its members (`at`, `visible`, `x`, `y`, `width`, `height`, `reset()`) are unchanged: rename the import and each use.

```slint
// fragment: before
import { Cursor } from "@atria/lib.slint";
property <bool> under-cursor: Cursor.visible && Cursor.at == root.id;
```

```slint
// fragment: after
import { KeyNavigation } from "@atria/lib.slint";
property <bool> under-cursor: KeyNavigation.visible && KeyNavigation.at == root.id;
```

### `IdleInhibitors` became part of `Idle`

`IdleInhibitors` and its file `@atria/idleinhibitors.slint` are gone. `inhibited`, `inhibitors` and `serving` are on `Idle`, and `Idle.idle-for` is false while anything inhibits, so an idle step no longer combines two globals. `org.freedesktop.ScreenSaver` is served only while a `Logic` window places `IdleInhibitorServer {}`, as `NotificationServer {}` serves its name. `IdleInhibitors.available` is `Idle.inhibitors-available` (the inhibitors can be listed); `Idle.available` still says whether the compositor has `ext-idle-notify-v1`.

```slint
// fragment: before
import { Idle } from "@atria/idle.slint";
import { IdleInhibitors } from "@atria/idleinhibitors.slint";
property <bool> away: Idle.idle-for(600s) && !IdleInhibitors.inhibited;
```

```slint
// fragment: after
import { Idle, IdleInhibitorServer } from "@atria/idle.slint";
property <bool> away: Idle.idle-for(600s);
// in a Logic window, to serve the bus name
IdleInhibitorServer { }
```

### `pointer-regions` became `InputRegion`

`LayerWindow.pointer-regions` and the `PointerRegion` struct are gone. Put an `InputRegion` into each element that takes the pointer; `pointer-input: PointerInput.regions` keeps its meaning, the window takes the pointer only there.

```slint
// fragment: before
pointer-input: PointerInput.regions;
pointer-regions: [{ x: panel.x, y: panel.y, width: panel.width, height: panel.height }];
panel := Rectangle { /* … */ }
```

```slint
// fragment: after
pointer-input: PointerInput.regions;
panel := Rectangle {
    InputRegion { width: parent.width; height: parent.height; }
    /* … */
}
```

The region follows the element wherever it is, so offsets you computed by hand for a nested or moving element go.
