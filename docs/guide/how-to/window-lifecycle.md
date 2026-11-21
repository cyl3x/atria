# A window that cleans up after itself

A window that clears its content when it hides and starts something when it shows.

```slint
import { KeyboardFocus, LayerWindow, Shell } from "@atria/lib.slint";

export component Launcher inherits LayerWindow {
    namespace: "launcher";
    starts-hidden: true;
    escape-hides: true;
    keyboard-focus: KeyboardFocus.exclusive;
    forward-focus: query;
    width: 320px;
    height: 100px;
    background: #303030;

    property <int> visits;

    callback shown();
    callback hidden();
    shown => { root.visits += 1; }
    hidden => { query.text = ""; }

    query := TextInput { color: white; }
    Text { y: 40px; text: @tr("opened {} times", root.visits); color: white; }
}
```

- **`shown()` and `hidden()`** are callbacks the window declares and the runtime calls; the order, what they skip and what ends a window is in [the lifecycle](../window-behaviour.md#window-lifecycle-shown-hidden-and-escape). `Surface.shown` and `Surface.visible` stay the state to bind; the events are the moment to act.
- **`forward-focus`** puts the keyboard focus on an element when the window is shown. `escape-hides: true` hides the window on an Escape no element accepts.
- **A `Timer` for a window that is shown** binds `running` to `Surface.shown`; a hidden window draws nothing and its timers stop. The lint [`timer-while-hidden`](../lints.md#timer-while-hidden) finds one that does not.
- **A secret field clears itself** when its window hides: [`SecretField`](lock-screen.md).

Reference: [`LayerWindow`](../reference/library/LayerWindow.md).
