# A window that takes keys

A panel that takes the keyboard while it is shown and handles arrows, Escape and Tab.

```slint
import { Keyboard, KeyboardFocus, Layer, LayerWindow, Shell } from "@atria/lib.slint";

export component Menu inherits LayerWindow {
    namespace: "menu";
    layer: Layer.overlay;
    starts-hidden: true;
    keyboard-focus: KeyboardFocus.exclusive;
    // the focus is on `keys` when the window gets the keyboard
    forward-focus: keys;
    background: #303030;
    width: 240px;
    height: 160px;

    property <[string]> items: ["Wi-Fi", "Bluetooth", "Audio"];
    property <int> cursor;

    // wraps the content: a key a focused child rejects reaches it
    keys := FocusScope {
        key-pressed(event) => {
            if event.text == Key.DownArrow {
                root.cursor = min(root.cursor + 1, root.items.length - 1);
                return accept;
            }
            if event.text == Key.UpArrow {
                root.cursor = max(root.cursor - 1, 0);
                return accept;
            }
            if event.text == Key.Escape {
                Shell.hide("menu");
                return accept;
            }
            // Tab and Shift+Tab keep their meaning
            reject
        }
        VerticalLayout {
            for item[index] in root.items: Text {
                text: item;
                color: index == root.cursor ? yellow : white;
            }
        }
    }
}

export component Wheel inherits LayerWindow {
    namespace: "wheel";
    anchors: { bottom: true };
    background: #202020;
    HorizontalLayout {
        // a button of a touch wheel presses a key in the shell's own windows
        Text { text: "down"; color: white; TouchArea { clicked => { Keyboard.send(Key.DownArrow, {}); } } }
        Text { text: "up"; color: white; TouchArea { clicked => { Keyboard.send(Key.UpArrow, {}); } } }
    }
}
```

- **`keyboard-focus`**: `exclusive` while the window is shown (a switcher, a menu that must not lose keys), `on-click` for keys only after the user clicks it, `none` (the default) for a bar nobody types into. A per-output window gets the keyboard on one output only: a handler on the others should ignore keys.
- **`forward-focus`** puts the Slint focus on an element when the window is shown. Wrap the content in the `FocusScope` that handles keys: a key goes to the focused element and, if it rejects it, to the `FocusScope`s around it, not to its siblings. A `FocusScope` laid over the content instead takes the focus on the first press, which then never reaches the area under it; one that must lie on top needs `focus-on-click: false` ([`focus-scope-over-areas`](../lints.md#focus-scope-over-areas) warns about it).
- **Return `reject` for keys you do not handle.** `Key.Tab` and `Key.Backtab` move the focus through the elements that take part in tab traversal (`TextInput` does, a `FocusScope` only with `focus-on-tab-navigation: true`).
- **Escape.** `escape-hides: true` hides the window on an Escape no element accepts; a `PopupWindow` takes its own Escape first.
- **`Keyboard.send(text, modifiers)`** presses and releases a key in the shell's own windows, as a touch wheel or a controller would. It never reaches another application. [Touch keys](touch.md) press and release separately.
- **Controller keys** (`pad-key-pressed`) arrive as the same keys in the window that has the keyboard unless the window declares the handler itself.
- **Cursor navigation** without a handler of your own: [keyboard navigation](key-navigation.md).

Reference: [`Keyboard`](../reference/library/Keyboard.md), [`LayerWindow`](../reference/library/LayerWindow.md).
