# Touch keys

An on-screen keyboard that shows for a touch on a text field and types into it.

```slint
import { ClickArea, Keyboard, KeyboardFocus, Layer, LayerWindow } from "@atria/lib.slint";

component Key inherits Rectangle {
    in property <string> text;
    // what the key sends: a character, or a `Key`
    in property <string> key: root.text;
    width: 32px;
    height: 32px;
    background: area.pressed ? #606060 : #404040;
    border-radius: 4px;
    Text { text: root.text; color: white; }
    area := ClickArea {
        // acts when touched, and the release always follows, so a key is never left down
        pressed-with(button) => { Keyboard.press(root.key, {}); }
        released-with(button) => { Keyboard.release(root.key, {}); }
        // a long press repeats
        held(button) => { Keyboard.send(root.key, {}); }
        hold-delay: 400ms;
        hold-interval: 40ms;
    }
}

// the on-screen keyboard shows while a text field has the focus and the last input was a touch
export component OnScreenKeyboard inherits LayerWindow {
    namespace: "osk";
    layer: Layer.overlay;
    anchors: { bottom: true, left: true, right: true };
    // it must not take the focus from the field it types into
    keyboard-focus: KeyboardFocus.none;
    starts-hidden: true;
    shown-while: Keyboard.touch-typing;
    background: #202020;

    HorizontalLayout {
        alignment: center;
        spacing: 3px;
        padding: 6px;
        for letter in ["q", "w", "e", "r", "t", "y"]: Key { text: letter; }
        Key { text: "⌫"; key: Key.Backspace; }
        Text { text: "hide"; color: white; TouchArea { clicked => { Keyboard.dismiss(); } } }
    }
}
```

- **`Keyboard.touch-typing`** is true while a text field of the shell has the focus and the latest input was a touch on that field's window: bind `shown-while` to it. It turns false when the field loses the focus, a key comes from the keyboard or a pointer button is pressed. `Keyboard.input-type` says what the field takes (`text`, `password`, `number`, `decimal`) so the keyboard can show a number pad, and `Keyboard.dismiss()` ends `touch-typing` until the next touch.
- **`KeyboardFocus.none`** for the keyboard window, so it never takes the focus from the field. A touch on a window with `none` does not count as typing.
- **`Keyboard.press(text, modifiers)` and `Keyboard.release(text, modifiers)`** put a key down and lift it, for a key that acts when touched and repeats. Pair them with `ClickArea`'s `pressed-with` and `released-with`: every press is followed by a release, including a cancelled touch. A key that is pressed and never released stays down for the focused element. `Keyboard.send(text, modifiers)` is both at once, for a button that acts once.
- **Repeat.** `ClickArea.held` repeats after `hold-delay` (400 ms) every `hold-interval` (40 ms).
- **Reach.** These keys go to the shell's own windows, the one that has the keyboard first, and to no other client. Typing into another application is [`InputMethod`](../reference/library/InputMethod.md) (`InputMethodKeyboard {}` in a `Logic` window), which commits text to the field of the client that has an input method active.
- **The lock screen's field** counts: a tap on it shows the keyboard too ([a lock screen](lock-screen.md), [a greeter](greeter.md)).

Reference: [`Keyboard`](../reference/library/Keyboard.md), [`ClickArea`](../reference/library/ClickArea.md).
