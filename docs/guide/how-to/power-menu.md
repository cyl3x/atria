# A power menu

Lock, log out, suspend, reboot and power off, with a second press for the ones that lose work.

```slint
import { KeyboardFocus, Layer, LayerWindow, Surface } from "@atria/lib.slint";
import { Lock } from "@atria/lock.slint";
import { Session, SessionActionKind, SessionPermission } from "@atria/session.slint";

export component SessionMenu inherits LayerWindow {
    namespace: "session";
    layer: Layer.overlay;
    keyboard-focus: KeyboardFocus.exclusive;
    starts-hidden: true;
    escape-hides: true;
    background: #303030;
    width: 200pt;
    height: 180pt;

    // opened with `atria msg call session`, which a key binding sends
    callback session();
    session => { Surface.show(); }

    // the action that waits for its second press, by name; empty when none does
    property <string> armed;
    Timer {
        interval: 4s;
        running: root.armed != "";
        triggered => { root.armed = ""; }
    }
    callback hidden();
    hidden => { root.armed = ""; }

    pure function name(action: SessionActionKind) -> string {
        if action == SessionActionKind.power-off { return "power off"; }
        if action == SessionActionKind.reboot { return "reboot"; }
        if action == SessionActionKind.suspend { return "suspend"; }
        if action == SessionActionKind.log-out { return "log out"; }
        return "hibernate";
    }

    VerticalLayout {
        padding: 6pt;
        spacing: 3pt;
        Text {
            text: @tr("lock");
            color: Lock.available ? white : gray;
            TouchArea {
                enabled: Lock.available;
                clicked => { Surface.hide(); Lock.lock(); }
            }
        }
        // only what logind allows is enabled
        for state in Session.actions: Text {
            text: root.armed == root.name(state.id) ? @tr("really {}?", root.name(state.id)) : root.name(state.id);
            color: state.permission != SessionPermission.no ? white : gray;
            TouchArea {
                enabled: state.permission != SessionPermission.no;
                clicked => {
                    if (state.id == SessionActionKind.power-off || state.id == SessionActionKind.reboot || state.id == SessionActionKind.log-out)
                        && root.armed != root.name(state.id) {
                        root.armed = root.name(state.id);
                        return;
                    }
                    Surface.hide();
                    Session.perform(state.id);
                }
            }
        }
    }
}
```

- **`Session.actions`** lists the actions logind knows (`SessionActionKind`: `power-off`, `reboot`, `suspend`, `hibernate`, `log-out`) with a `permission` (`yes`, `authenticate` for what asks for a password first, or `no`); `Session.action(kind)` answers one row, such as `Session.action(SessionActionKind.reboot).permission`, and `Session.perform(action)` does one. A global with nothing to ask of logind has `Session.available` false.
- **`Lock.lock()`** locks the session; it needs a [`LockWindow`](lock-screen.md) in the config. Hide the menu first so it is not over the lock.
- **The second press** is a property and a `Timer` that runs only while it waits, so nothing wakes at rest. Clear it in `hidden()`. A dialog that must not act on a stray key adds [`Armed`](consent.md).
- **Opening** from a key: a handler (`callback session();` with `Surface.show()`) and `bindsym … nop atria call session` ([a key binding](key-binding.md)).

Reference: [`Session`](../reference/library/Session.md), [`Lock`](../reference/library/Lock.md).
