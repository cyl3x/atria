# Keyboard navigation

Arrow keys, or a controller's D-pad, over your controls, with Return or Space to act.

```slint
import { KeyNavigation, KeyboardFocus, LayerWindow, SliderArea } from "@atria/lib.slint";

component Tile inherits Rectangle {
    in property <string> id;
    in property <string> text;
    callback pressed(string);

    // the cursor is drawn by a binding, not a handler
    property <bool> under-cursor: KeyNavigation.visible && KeyNavigation.at == root.id;
    width: 48pt;
    height: 30pt;
    background: #303030;
    border-radius: 4pt;
    border-width: 2px;
    border-color: root.under-cursor ? #83a598 : transparent;

    // the cursor rests on elements with an id, a role and a default action
    accessible-role: button;
    accessible-id: root.id;
    accessible-label: root.text;
    accessible-action-default => { root.pressed(root.id); }

    Text { text: root.text; color: white; }
    TouchArea { clicked => { root.pressed(root.id); } }
}

export component Menu inherits LayerWindow {
    namespace: "menu";
    anchors: { top: true, left: true };
    keyboard-focus: KeyboardFocus.on-click;
    // arrows move the cursor, Return and Space act
    key-navigation: true;
    background: #202020;

    property <float> level: 0.5;

    VerticalLayout {
        padding: 9pt;
        spacing: 6pt;
        for row in 2: HorizontalLayout {
            spacing: 6pt;
            for column in 3: Tile {
                id: "tile-" + (row * 3 + column + 1);
                text: "" + (row * 3 + column + 1);
                pressed(id) => { debug(id); }
            }
        }
        // Left and Right step a slider
        slider := SliderArea {
            height: 20pt;
            value: root.level;
            accessible-id: "level";
            accessible-label: "level";
            moved(value) => { root.level = value; }
            Rectangle {
                border-width: 2px;
                border-color: KeyNavigation.visible && KeyNavigation.at == "level" ? #83a598 : transparent;
                Rectangle { width: parent.width * slider.shown-value; background: #83a598; }
            }
        }
    }
}
```

- **`key-navigation: true`** on the window moves a keyboard cursor over its elements with the arrows and acts on the one under it with Return or Space. The window takes these keys before its elements do, so a window whose own `FocusScope` handles arrows leaves it off. It is read when the window is created.
- **What the cursor rests on:** an element with an `accessible-id`, an accessible role and a default action (`accessible-action-default`, which Return and Space run) or increment and decrement actions (which Left and Right run, as a `SliderArea` has). `accessible-enabled: false` skips it.
- **Drawing it.** `KeyNavigation.at` is the `accessible-id` of the element under the cursor and `KeyNavigation.visible` says to draw it; bind the look to them (`KeyNavigation.visible && KeyNavigation.at == root.id`). `KeyNavigation.x`, `y`, `width` and `height` give its rectangle. `visible` turns false when the pointer moves over the window.
- **The rules.** The first arrow places the cursor on the first element in reading order (top, then left); after that an arrow moves to the nearest element beyond the current one's edge in its direction, and with none that way it stays. Sideways, an element in line with the current one beats one that is not. While a popup is open, only its elements count.
- **Text fields.** While a text input has the focus, the keys go to it; let it release the focus itself (`accepted => { self.clear-focus(); }`).
- **Content that switches** while the window stays shown calls `KeyNavigation.reset()`, so the next key places the cursor on the first element of the new content.
- **A controller** works the same way: its D-pad arrives as the arrows, `confirm` as Return and `back` as Escape ([a window that takes keys](keyboard-focus.md)).
- **The window takes the keyboard** as it should: `KeyboardFocus.on-click` or `exclusive`.

Reference: [`KeyNavigation`](../reference/library/KeyNavigation.md).
