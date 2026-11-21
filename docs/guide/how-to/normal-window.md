# A window the compositor manages

A window that behaves like any program's: the compositor places it, tiles it or floats it, and draws its frame.

```slint
import { CloseResponse, NormalWindow, Shell } from "@atria/lib.slint";

// a floating dialog: its preferred size is its size, and the compositor centres it
export component About inherits NormalWindow {
    namespace: "about";
    title: "About";
    floating: true;
    starts-hidden: true;
    escape-hides: true;
    preferred-width: 320px;
    preferred-height: 120px;
    Text { text: @tr("about this shell"); }
}

// a tiled window the user can resize, closed by the compositor only after a warning
export component Notes inherits NormalWindow {
    namespace: "notes";
    title: "Notes";
    starts-hidden: true;
    preferred-width: 480px;
    preferred-height: 320px;

    property <bool> dirty: true;
    property <bool> warned;

    callback close-requested() -> CloseResponse;
    close-requested => {
        if root.dirty && !root.warned {
            root.warned = true;
            return CloseResponse.keep;
        }
        root.warned = false;
        CloseResponse.hide
    }

    VerticalLayout {
        Text { text: @tr("unsaved text"); }
        Text { text: @tr("open the about dialog"); TouchArea { clicked => { Shell.show("about"); } } }
    }
}
```

- **When.** A dialog or a tiled panel that behaves like an application window is a `NormalWindow`. A bar, an overlay or anything that must sit above fullscreen windows stays a `LayerWindow`.
- **Size.** The preferred size is the initial one; the compositor's size wins where it names one. `floating: true` sends the preferred size as both minimum and maximum, which sway and Hyprland float and centre; the window can't be resized.
- **Frame.** `decorations` says who draws the title bar and border: `Decorations.client` (the default) or `Decorations.server`.
- **Properties.** `namespace` is the application id compositors match rules against. It takes `starts-hidden`, `shown-while`, `linger`, `hide-after`, `group`, `inhibit-idle`, `key-navigation` and `escape-hides` as a `LayerWindow` does, and none of layer shell's placement.
- **Closing from the compositor** (the title bar's button, a kill command) hides the window; it stays hidden until `Shell.show` shows it, also if it started shown. A window that must be asked first declares `close-requested() -> CloseResponse` and answers `keep` to stay.
- **The keyboard** goes to it when it maps, so a window that asks for approval keeps [`Armed`](consent.md). It is not shown while the session is locked, and another program's window can cover it.

Reference: [`NormalWindow`](../reference/library/NormalWindow.md).
