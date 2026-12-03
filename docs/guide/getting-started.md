# Getting started

In about fifteen minutes you build a bar with the time and the volume. A click mutes, and the wheel changes the volume.

You need atria installed and a compositor running ([install and start atria](how-to/install.md)): sway 1.11 or later, with its own `bar { }` block removed. Hyprland 0.54 or later and niri 25.08 or later work as an alpha. Any other Wayland compositor with layer shell shows the windows, but has no workspaces or window list ([compositors](compositors.md)). A little Slint helps: components, properties and bindings. [Slint for shells](slint-for-shells.md) is one page with the parts a config uses.

Write the config first and start the shell second, so the first thing on screen is the bar and not an error window.

## 1. Write a first bar

A config is a directory with a `shell.slint` and the files it imports. By default it is `~/.config/atria`. Create `~/.config/atria/shell.slint`:

```slint
import { ExclusiveZone, LayerWindow } from "@atria/lib.slint";
import { Clock } from "@atria/clock.slint";
import { Palette } from "std-widgets.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    per-output: true;
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: Palette.background;

    HorizontalLayout {
        padding: 9pt;
        Text { text: Clock.format(Clock.now, "%H:%M"); }
    }
}
```

- `import ... from "@atria/lib.slint"` brings in the library: `LayerWindow` is the window kind. A service comes from a file of its own: `import { Clock } from "@atria/clock.slint"` is the time. The library has no style, so the colours come from Slint's `Palette`.
- `export component Bar inherits LayerWindow` declares a window. The runtime shows every exported component that inherits a window kind.
- `anchors` sticks it to the top, left and right edges, so it stretches along the top. `per-output` puts one on every monitor, and `exclusive-zone: ExclusiveZone.auto` keeps other windows from covering it.
- The layout inside gives the window its height: a window is as large as its content.
- `Clock.format(Clock.now, "%H:%M")` is a binding: the label changes when the minute does. The clock wakes the machine once a minute and no more often.

A bigger config splits into files that `shell.slint` imports ([the config directory](concepts.md#the-config-directory)).

## 2. Start it

In a terminal of your session, start the shell. `--hot` replaces the windows about a tenth of a second after every save:

```sh
atria --hot
```

The bar appears along the top of the screen with the time at its left, and the terminal prints the log. If the service of [the install page](how-to/install.md) already runs, the bar is already there and the command is not needed.

Change `"%H:%M"` to `"%a %H:%M"` and save: the bar redraws, and the clock now starts with the day of the week. Change it back.

## 3. Reload, check and read the log

`atria msg reload` replaces the windows with the new version of the config. What services keep survives it.

With `--hot`, the windows are replaced about a tenth of a second after a save. A save that does not compile does not take the bar away: the previous version keeps running and the errors go to the log. Only a config that is broken at startup shows an error window along the top of the screen, with the same messages.

Put a typo in `shell.slint`, such as `anchor:` for `anchors:`, and save. The bar stays as it was, and the terminal prints the error. Check the config without running it:

```sh
atria check
```

```text
error: Unknown property anchor in LayerWindow. Did you mean 'anchors'?
 --> shell.slint:8:5
  |
8 |     anchor: { top: true, left: true, right: true };
  |     ^^^^^^
```

Fix the typo. Every problem prints with its file, line and column and the line it is on; `--format short` prints one line each. The exit code is 0 when there are none. The check compiles the config as the shell does and creates every window once, without a display or a service, so an editor or a build can run it on every save. It also prints [lints](lints.md): pitfalls that compile but cost wakeups or do something other than meant. `--deny-warnings` makes any warning exit 1.

The log is the first place to look when something is wrong: the terminal of `atria --hot`, which prints to stderr. `RUST_LOG=atria=debug` prints a line per event from the services. A service that shows nothing may be unavailable rather than broken ([troubleshooting](troubleshooting.md)).

## 4. A service value and a click

The volume is the first value from a service. Import `Audio` and `ClickArea`, and replace the config; a click mutes, and the wheel changes the volume:

```slint
import { ClickArea, ExclusiveZone, LayerWindow } from "@atria/lib.slint";
import { Audio } from "@atria/audio.slint";
import { Clock } from "@atria/clock.slint";
import { Palette } from "std-widgets.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    per-output: true;
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: Palette.background;

    HorizontalLayout {
        padding: 9pt;
        spacing: 9pt;

        Text {
            text: !Audio.has-sink ? @tr("no sound")
                : Audio.sink.muted ? @tr("muted")
                : @tr("{} %", Math.round(Audio.sink.volume * 100));

            ClickArea {
                clicked => { Audio.set-muted(Audio.sink.id, !Audio.sink.muted); }
                stepped(steps) => {
                    Audio.set-volume(Audio.sink.id, clamp(Audio.sink.volume + steps * 0.05, 0, 1));
                }
            }
        }
        Rectangle { horizontal-stretch: 1; }
        Text { text: Clock.format(Clock.now, "%H:%M"); }
    }
}
```

After you save, the bar shows the volume as a percentage at the left, with the clock at the right. Click it: it reads "muted". Click again and turn the wheel over it: the percentage moves in steps of 5.

- **A read.** `Audio.sink` is PipeWire's default output, and it means something only while `Audio.has-sink` is true. The same shape, `has-...` beside a value, is used wherever a value can be missing, so a machine without PipeWire shows "no sound" and the bar still works ([availability](concepts.md#availability)).
- **The volume** is a fraction from 0 to 1, above 1 when boosted. `Math.round(volume * 100)` makes the percentage.
- **`@tr("{} %", ...)`** marks visible text for translation, with `{}` for the value. In a translated config text is not built with `+`.
- **A call.** `Audio.set-muted(id, muted)` and `Audio.set-volume(id, value)` are actions, called from handlers. Writes are absolute: the code works the target out from the latest volume, and the change from PipeWire updates the label.
- **`ClickArea`** is a `TouchArea` that also reports the wheel as `stepped(steps)`, in whole notches: positive when the wheel turns up. It is the element for this, not a Slint `Slider` or `Switch`: those assign their own value and lose the binding to the service on the first use ([binding and assignment](slint-for-shells.md#binding-and-assignment)).
- **Services start on reference.** Importing `Audio` and reading it starts the audio service. What costs something, such as a sampled number or a scan, runs only while a shown window reads it ([counting windows](concepts.md#counting-windows)).

## Next

- [Tutorial](tutorial/README.md): grow the bar with workspaces, a battery, a panel that opens from the bar and from a key, and a theme from `settings.toml`.
- [Previewing](previewing.md): look at a config, click and type into it, without touching your desktop.
- [Concepts](concepts.md) and the [how-to pages](how-to/README.md).
- [`examples/gnotria`](../../examples/gnotria/) is a whole shell to read, and [editor setup](editor-setup.md) makes your editor understand `@atria`.
