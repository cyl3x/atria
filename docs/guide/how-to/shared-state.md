# Share a value between windows

To let one window set a value and another read it, across reloads and, for `Saved`, across restarts:

```slint
import { LayerWindow } from "@atria/lib.slint";

// the same in every window, kept across reloads
export global State {
    in-out property <int> clicks;
    in-out property <string> panel;
}

// also kept across restarts, in `$XDG_STATE_HOME/atria/saved.json`
export global Saved {
    in-out property <[string]> pinned;
}

export component Bar inherits LayerWindow {
    namespace: "bar";
    per-output: true;
    anchors: { top: true, left: true, right: true };
    background: #202020;

    // this window's own copy: each bar counts alone
    property <int> own;

    HorizontalLayout {
        spacing: 6pt;
        Text { text: @tr("all bars: {}", State.clicks); color: white; }
        Text { text: @tr("this bar: {}", root.own); color: white; }
        Text { text: @tr("{} pinned", Saved.pinned.length); color: white; }
    }
    TouchArea {
        clicked => {
            State.clicks += 1;
            root.own += 1;
        }
    }
}
```

**Adapting it**
- To share a flag between windows, put it in `State`: a global of the config's own is a separate copy in every window ([globals are per window](../concepts.md#globals-are-per-window)).
- To keep it across restarts, put it in `Saved`.
- For what a reload keeps, the init rule, values the code sets and not bindings, and when `Saved` is written, see [`State`, `Saved` and `Settings`](../concepts.md#state-saved-and-settings).

Reference: [settings](../reference/settings.md).
