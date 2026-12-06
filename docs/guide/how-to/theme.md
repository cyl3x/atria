# Let the user set values and colours in `settings.toml`

To let the user change a value in `settings.toml`, with a default in the config, and to keep a `Theme` global every window reads:

`shell.slint`:

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Theme } from "theme.slint";

export struct Pin {
    name: string,
    command: string,
}

// every setting the config reads, each with a default: the config works with no settings.toml
export global Settings {
    in property <string> terminal: "foot";
    in property <int> columns: 3;
    in property <[string]> pinned: ["firefox"];
    in property <[Pin]> pins: [{ name: "mail", command: "thunderbird" }];
}

// a base window every window of the config inherits: the style is the config's
export component ShellWindow inherits LayerWindow {
    background: Theme.background;
}

export component Launcher inherits ShellWindow {
    namespace: "launcher";

    VerticalLayout {
        padding: Theme.padding;
        Text { text: @tr("terminal: {}, {} columns", Settings.terminal, Settings.columns); color: Theme.foreground; font-size: Theme.font-size; }
        for app in Settings.pinned: Text { text: app; color: Theme.foreground; }
        for pin in Settings.pins: Text { text: pin.name; color: Theme.accent; }
    }
}
```

`theme.slint`:

```slint
// `[theme]` in settings.toml fills these `in` properties by name; the defaults work without a file.
export global Theme {
    in property <color> background: #1d2021;
    in property <color> foreground: #ebdbb2;
    in property <color> accent: #83a598;
    in property <length> padding: 9pt;
    in property <length> font-size: 9pt;
    in property <length> radius: 9pt;
    in property <duration> animation-duration: 120ms;
}
```

`settings.toml`:

```toml
terminal = "alacritty"
columns = 4
pinned = ["firefox", "thunderbird"]

# an array of tables fills an array of structs
[[pins]]
name = "files"
command = "nautilus"

[theme]
accent = "#61afef"
# a length is a number of points
font-size = 10
# a duration is milliseconds, or a string with a unit
animation-duration = "200ms"
```

**Adapting it**
- To add a setting, declare an `in` property with a default in `Settings`; a `[table]` fills the global of its name, so `[theme]` fills `Theme`. Which values fit which type, and what happens to a wrong one, is in the [settings reference](../reference/settings.md).
- To style every window alike, inherit a base window (`ShellWindow`) that carries the background and font; the library has no style, so a [component](component.md) is where an element gets its look.
- To follow the desktop's colour scheme, bind the colours to `Appearance.dark`; Slint's `Palette` has its own scheme, which a config may use as it is.
- To switch the system's scheme from the config, run `gsettings`: the portal has no write method, so `Appearance` only follows. It works where the portal backend is GTK's or GNOME's; `Appearance.color-scheme` changes once the setting has.

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Appearance } from "@atria/appearance.slint";
import { Exec } from "@atria/exec.slint";

export component SchemeToggle inherits LayerWindow {
    namespace: "scheme-toggle";
    anchors: { top: true, right: true };
    width: 120px;
    height: 30px;
    background: Appearance.dark ? #202020 : #f0f0f0;

    TouchArea {
        clicked => {
            Exec.spawn(["gsettings", "set", "org.gnome.desktop.interface", "color-scheme", Appearance.dark ? "default" : "prefer-dark"]);
        }
    }
}
```

**Traps**
- A setting changes on a reload (`atria msg reload`, or `--hot` when the file changes), which creates every window anew: a placement bound to a setting takes the new value then. What a reload keeps is in [shared state](shared-state.md).
- `Settings` is per window, like every global, and every window reads the same file.

Reference: [settings](../reference/settings.md), [`Appearance`](../reference/library/Appearance.md).
