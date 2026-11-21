# A greeter

To log in through greetd, with the users, the sessions, PAM's questions and the failure:

```slint
import { AttemptStatus, KeyboardFocus, Layer, LayerWindow, Screen, SecretField } from "@atria/lib.slint";
import { Greetd, GreetdFailureReason, GreetdPhase } from "@atria/greetd.slint";
import { Session, SessionActionKind, SessionPermission } from "@atria/session.slint";

export component Greeter inherits LayerWindow {
    namespace: "greeter";
    layer: Layer.overlay;
    anchors: { top: true, bottom: true, left: true, right: true };
    keyboard-focus: KeyboardFocus.exclusive;
    per-output: true;
    background: #1d2021;

    property <int> user: 0;
    property <int> session: 0;

    VerticalLayout {
        alignment: center;
        spacing: 6pt;
        // outside greetd the lists are empty: `Greetd.available` says so
        if !Greetd.available: Text { text: @tr("not running under greetd"); color: white; horizontal-alignment: center; }
        for user[index] in Greetd.users: Text {
            text: user.name;
            color: index == root.user ? yellow : white;
            horizontal-alignment: center;
            TouchArea { clicked => { root.user = index; } }
        }
        for session[index] in Greetd.sessions: Text {
            text: session.name;
            color: index == root.session ? yellow : white;
            horizontal-alignment: center;
            TouchArea { clicked => { root.session = index; } }
        }
        // PAM's question, in the same field as the password
        if Greetd.phase == GreetdPhase.prompt: Text { text: Greetd.prompt; color: white; horizontal-alignment: center; }
        for notice in Greetd.notices: Text { text: notice.text; color: notice.error ? red : #bbbbbb; horizontal-alignment: center; }
        // greetd works on a call while its attempt is busy; a failed one says why, in greetd's words
        if Greetd.login-attempt().status == AttemptStatus.busy: Text { text: @tr("checking"); color: white; horizontal-alignment: center; }
        if Greetd.login-attempt().status == AttemptStatus.failed && Greetd.login-attempt().failure.reason != GreetdFailureReason.cancelled: Text { text: Greetd.login-attempt().failure.detail; color: red; horizontal-alignment: center; }
        HorizontalLayout {
            alignment: center;
            SecretField {
                width: 160pt;
                color: white;
                autofocus: true;
                enabled: Greetd.available && Greetd.login-attempt().status != AttemptStatus.busy;
                input-type: Greetd.phase == GreetdPhase.prompt && !Greetd.prompt-secret ? InputType.text : InputType.password;
                submitted(secret) => {
                    if Greetd.phase == GreetdPhase.prompt {
                        Greetd.answer(secret);
                    } else if root.user < Greetd.users.length {
                        // the session starts once PAM accepts, so `start` may follow at once
                        Greetd.login(Greetd.users[root.user].id, secret);
                        if root.session < Greetd.sessions.length {
                            Greetd.start(Greetd.sessions[root.session].id, true);
                        }
                    }
                }
            }
        }
        for state in Session.actions: Text {
            text: state.id == SessionActionKind.reboot ? @tr("reboot") : state.id == SessionActionKind.power-off ? @tr("power off") : "";
            color: state.permission != SessionPermission.no ? white : gray;
            horizontal-alignment: center;
            TouchArea { enabled: state.permission != SessionPermission.no; clicked => { Session.perform(state.id); } }
        }
        Text { text: Screen.name; color: #504945; horizontal-alignment: center; }
    }
}
```

**Adapting it**
- To run it, set the shell as greetd's greeter command (`atria --config <DIR>`, usually from a compositor started for the greeter).
- To preselect the last login, use `Greetd.remembered-user-id` and the user's `last-session-id`.
- To show a user's picture, give `user.avatar` to `Images.contain` while `user.has-avatar`.
- To answer PAM's own questions, show `Greetd.prompt` while `phase == prompt` and send the answer with `Greetd.answer`; to give the password at once, pass it to `Greetd.login`.
- To start the session, call `Greetd.start(session-id, remember)` right after `login`.
- To show the failure, read `Greetd.login-attempt()` and skip `cancelled`, which is not a failure to show.
- To offer reboot and power off, show [`Session`](power-menu.md) actions where `permission` isn't `no`, and ask a second press for the destructive ones.
- For a touch screen, add [touch keys](touch.md).

**Traps**
- Outside greetd `Greetd.available` is false and the users and sessions are empty. [Previewing](../previewing.md#a-greeter) shows the layout with a fake greetd.

Reference: [`Greetd`](../reference/library/Greetd.md), [`GreetdUser`](../reference/library/GreetdUser.md), [`GreetdPhase`](../reference/library/GreetdPhase.md), [`Session`](../reference/library/Session.md), [`SecretField`](../reference/library/SecretField.md).
