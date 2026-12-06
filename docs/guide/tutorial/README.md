# Tutorial: a bar and a panel in four steps

You grow the bar of [getting started](../getting-started.md) in `~/.config/atria/shell.slint` into a styled bar along the top of the screen, with workspaces, the volume and the battery, and a panel that lists the sound outputs, opens from the bar and from a terminal, and closes on Escape. The last step moves the look into `settings.toml`.

Start with the shell running as in getting started (`atria --hot`), so every save shows. After each step the bar shows what the step says; if yours looks different, compare your file with the checkpoint of that step ([step1](step1/shell.slint) to [step4](step4/shell.slint) in this directory). In a checkout of the repository:

```sh
diff ~/.config/atria/shell.slint docs/guide/tutorial/step1/shell.slint
```

Each checkpoint passes `atria check --deny-warnings`. To run one beside the running shell, [preview it](../previewing.md); `atria check --config docs/guide/tutorial/step1` tells whether it loads without showing it.

Steps 2 and 3 use PipeWire (volume) and UPower (battery). A machine without them shows "no sound" and no battery, and the bar still works: that is [availability](../concepts.md#availability).

## Step 1: workspaces and the clock

Replace the three imports at the top of `shell.slint`. `Compositor` is the compositor's service, and `Palette` is no longer needed:

```slint
// fragment: the imports
import { ExclusiveZone, LayerWindow } from "@atria/lib.slint";
import { Clock } from "@atria/clock.slint";
import { Compositor } from "@atria/compositor.slint";
```

Below them add a `Theme` for the colours and sizes, and a button for one workspace:

```slint
// fragment: the theme and the button
export global Theme {
    out property <color> background: #282828;
    out property <color> foreground: #ebdbb2;
    out property <color> selection: #504945;
    out property <length> padding: 6pt;
    out property <length> radius: 4pt;
}

component WorkspaceButton inherits Rectangle {
    in property <string> name;
    in property <bool> active;
    callback clicked();

    accessible-role: button;
    accessible-label: root.name;
    accessible-action-default => { root.clicked(); }
    border-radius: Theme.radius;
    background: root.active ? Theme.selection : transparent;

    Text {
        text: root.name;
        color: Theme.foreground;
        horizontal-alignment: center;
        vertical-alignment: center;
    }
    TouchArea { clicked => { root.clicked(); } }
}
```

In `Bar`, set `background: Theme.background;` and replace the `HorizontalLayout` with a button per workspace, a stretching gap and the date and time. The volume leaves here and returns in step 2.

```slint
// fragment: the bar's layout
HorizontalLayout {
    padding: Theme.padding;
    spacing: Theme.padding;

    for workspace in Compositor.workspaces: WorkspaceButton {
        min-width: 24pt;
        name: workspace.name;
        active: workspace.focused;
        clicked => { Compositor.activate-workspace(workspace.id); }
    }
    Rectangle { horizontal-stretch: 1; }
    Text {
        text: Clock.format(Clock.now, "%a %d.%m  %H:%M");
        color: Theme.foreground;
        vertical-alignment: center;
    }
}
```

Save. The bar is dark, with a button per workspace at the left and the date and time at the right. Click another workspace's button: the compositor switches to it, and the highlight moves.

Notice:

- `WorkspaceButton` is a component of your own; its `in` properties are set from outside.
- `Compositor.workspaces` is a list of rows ([`CompositorWorkspace`](../reference/library/CompositorWorkspace.md)), empty where no compositor backend exists ([compositors](../compositors.md)).
- `Clock.format` takes a strftime pattern. Nothing in your config runs a timer.
- `Theme` holds every colour and size: a shell owns its tokens ([styling](../concepts.md#styling)).

## Step 2: volume and battery

Import the volume and the battery, and add a `good` colour to `Theme`:

```slint
// fragment: the imports
import { ClickArea, ExclusiveZone, LayerWindow } from "@atria/lib.slint";
import { Audio } from "@atria/audio.slint";
import { Power, PowerChargeState } from "@atria/power.slint";
```

```slint
// fragment: the colour
out property <color> good: #b8bb26;
```

In the layout, between the gap and the clock, add the volume of getting started in `Theme`'s colours, and the battery:

```slint
// fragment: the volume and the battery
Text {
    text: !Audio.has-sink ? @tr("no sound")
        : Audio.sink.muted ? @tr("muted")
        : @tr("{} %", Math.round(Audio.sink.volume * 100));
    color: Theme.foreground;
    vertical-alignment: center;

    ClickArea {
        clicked => { Audio.set-muted(Audio.sink.id, !Audio.sink.muted); }
        stepped(steps) => {
            Audio.set-volume(Audio.sink.id, clamp(Audio.sink.volume + steps * 0.05, 0, 1));
        }
    }
}
if Power.has-summary: Text {
    text: @tr("{} %", Math.round(Power.summary.level * 100));
    color: Power.summary.state == PowerChargeState.charging ? Theme.good : Theme.foreground;
    vertical-alignment: center;
}
```

Save. The bar shows the volume, and on a laptop the battery level, green while charging. Click the volume and turn the wheel over it, as in getting started.

Notice:

- `if Power.has-summary` leaves the element out on a desktop: `Power.summary` is all batteries together, and it means something only while `has-summary` is true ([availability](../concepts.md#availability)).
- Enums compare by name, `PowerChargeState.charging`, never by a string.
- The bar is always shown, so what it reads is read all day. `atria msg why Audio` shows which windows read what of a service ([counting windows](../concepts.md#counting-windows)).

## Step 3: a panel

A click on the volume now opens a panel of its own, `Outputs`, that lists the sound outputs and chooses one. In the volume's `ClickArea`, replace the click with a toggle, and import what the panel needs:

```slint
// fragment: the imports
import { ClickArea, ExclusiveZone, KeyboardFocus, LayerWindow, Lists, Shell, Surface } from "@atria/lib.slint";
import { Audio, AudioDevice } from "@atria/audio.slint";
```

```slint
// fragment: the volume's click
clicked => { Shell.toggle("outputs"); }
```

Below `Bar`, add a second window:

```slint
// fragment: the panel's window
export component Outputs inherits LayerWindow {
    namespace: "outputs";
    anchors: { top: true, right: true };
    starts-hidden: true;
    linger: 150ms;
    keyboard-focus: KeyboardFocus.on-click;
    escape-hides: true;

    Rectangle {
        background: Theme.background;
        border-radius: Theme.radius;
        opacity: Surface.visible ? 1 : 0;
        animate opacity { duration: root.linger; }

        VerticalLayout {
            padding: Theme.padding;
            spacing: Theme.padding / 2;

            Text { text: @tr("Output"); color: Theme.foreground; font-weight: 700; }
            for index in Lists.filter-audio-device(Audio.devices, [Lists.equals("direction", "output")]): Rectangle {
                property <AudioDevice> device: Audio.devices[index];
                min-height: 20pt;
                border-radius: Theme.radius;
                background: self.device.default ? Theme.selection : transparent;
                accessible-role: button;
                accessible-label: self.device.description;
                accessible-action-default => { Audio.set-default(self.device.id); }

                Text {
                    text: parent.device.description;
                    color: Theme.foreground;
                    vertical-alignment: center;
                }
                TouchArea { clicked => { Audio.set-default(parent.device.id); } }
            }
        }
    }
}
```

Save. Click the volume: a panel with the sound outputs fades in at the top right, and the current output is highlighted. Click another output: the highlight follows. Press Escape, or click the volume again: the panel fades out. From a terminal, `atria msg toggle outputs` does the same; a key does it without a process ([a key that opens a window](../how-to/key-binding.md)). The mute click is gone, and the wheel still changes the volume.

Notice:

- A second exported component is a second window; `namespace` is how `Shell` and `atria msg` find it ([a panel the bar opens](../how-to/panel-window.md)).
- A window with `starts-hidden: true` reads nothing from services until it shows, so the list costs nothing while the panel is closed ([counting windows](../concepts.md#counting-windows)).
- Toggle the panel twice within 150 ms: the second show cancels the unmap, and the panel fades back in ([animating a window](../window-behaviour.md#animating-a-window-in-and-out)).
- `Lists.filter-audio-device` answers with indices, and `Audio.devices[index]` is the row ([lists](../lists.md)).
- The panel has its own copy of `Theme`: globals are per window, and state that windows share goes in a global named `State` ([concepts](../concepts.md#globals-are-per-window)).

## Step 4: a theme from `settings.toml`

Export `Theme` as it is and change its properties from `out` to `in`, so the settings can fill them:

```slint
// fragment: the theme
in property <color> background: #282828;
in property <color> foreground: #ebdbb2;
in property <color> selection: #504945;
in property <color> good: #b8bb26;
in property <length> padding: 6pt;
in property <length> radius: 4pt;
```

Create `~/.config/atria/settings.toml` beside `shell.slint`:

```toml
# settings.toml
[theme]
background = "#1d2021"
selection = "#665c54"
padding = 8
```

Save. The bar's background is darker and its padding wider, and the panel follows. Remove a key and save: the default of the `.slint` file comes back.

Notice:

- A table fills the exported global of its name, key by key; a length is a number of points ([settings](../reference/settings.md)).
- A wrong key is reported with file, line and column by `atria check --config docs/guide/tutorial/step4`, and the running shell logs it and keeps the default.

## Where to go from here

Continue the bar with:

- [A panel the bar opens](../how-to/panel-window.md): the panel of step 3, in its shortest form.
- [An OSD](../how-to/osd.md): the volume for a moment after it changed.
- [Let the user set values and colours in `settings.toml`](../how-to/theme.md): the settings of step 4, with the conversion of every type.

Then read the [concepts](../concepts.md) behind what you wrote, and browse the [library reference](../reference/library/README.md) for what else a bar can show. Measure what you built with `atria check --stats` ([find what costs](../how-to/find-what-costs.md)).
