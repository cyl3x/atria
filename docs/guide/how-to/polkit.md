# An authentication dialog

To show polkit's requests in a dialog: the action's message, who authenticates, PAM's questions and the program a `pkexec` runs:

```slint
import { Armed, KeyboardFocus, Layer, LayerWindow, Logic, SecretField } from "@atria/lib.slint";
import { Polkit, PolkitAgent, PolkitPhase } from "@atria/polkit.slint";

export component Agents inherits Logic {
    // the session's authentication agent while this exists
    PolkitAgent { }
}

export component PolkitDialog inherits LayerWindow {
    namespace: "polkit";
    layer: Layer.overlay;
    keyboard-focus: KeyboardFocus.exclusive;
    starts-hidden: true;
    shown-while: Polkit.has-request;
    background: #303030;
    width: 380px;
    height: 220px;

    // a key meant for another window must not answer
    armed := Armed { key: Polkit.request.id; }

    VerticalLayout {
        padding: 6pt;
        spacing: 6pt;
        Text { text: Polkit.request.message; color: white; wrap: word-wrap; }
        // who authenticates, when polkit offers several
        if Polkit.request.identities.length > 1: HorizontalLayout {
            spacing: 6pt;
            for identity in Polkit.request.identities: Text {
                text: identity.name;
                color: identity.id == Polkit.request.identity-id ? yellow : white;
                TouchArea { clicked => { Polkit.select-identity(Polkit.request.id, identity.id); } }
            }
        }
        // what PAM said: a fingerprint reader's instruction, or what went wrong
        for notice in Polkit.request.notices: Text { text: notice.text; color: notice.error ? red : #bbbbbb; }
        // polkit's helper sends nothing for a refused answer: the config says so itself
        if Polkit.request.failures > 0 && Polkit.request.phase != PolkitPhase.checking
            && !(Polkit.request.notices.length > 0 && Polkit.request.notices[Polkit.request.notices.length - 1].error): Text {
            text: @tr("Wrong password. Try again.");
            color: red;
        }
        if Polkit.request.phase == PolkitPhase.prompt: Text { text: Polkit.request.prompt; color: white; }
        SecretField {
            color: white;
            autofocus: true;
            // a new request, or another identity, clears the field
            key: Polkit.request.id + Polkit.request.identity-id;
            enabled: Polkit.request.phase == PolkitPhase.prompt && armed.armed;
            input-type: Polkit.request.prompt-secret ? InputType.password : InputType.text;
            submitted(secret) => { Polkit.answer(Polkit.request.id, secret); }
        }
        Text {
            text: @tr("cancel");
            color: #bbbbbb;
            TouchArea { clicked => { Polkit.cancel(Polkit.request.id); } }
        }
    }
}
```

**Adapting it**
- To become the session's authentication agent, place `PolkitAgent {}` in a `Logic` window.
- To show the request, read `Polkit.request` while `Polkit.has-request`: `message`, `details` (the program and command line of a `pkexec`: the user decides on them), `icon-name`, and `Polkit.queued`.
- To choose who authenticates, list `identities` and call `Polkit.select-identity`.
- To ask PAM's question, show `prompt` while `phase == prompt` and call `Polkit.answer(request.id, text)`; to give up, call `cancel(request.id)`.
- To show a wrong password, show your own notice while `failures` is above 0, PAM's last notice is not an error and `phase` is not `checking`; for a spinner and a reason, read `Polkit.answer-attempt(request.id)`.
- To end a `failed` request, call `cancel` or pick another identity.

**Traps**
- Clear the field when `request.id` changes (`SecretField.key`): polkitd may replace a request while the user types, and a call for another request does nothing.
- The dialog takes the keyboard, so [`Armed`](consent.md) with `key` set to the request id keeps a stray key from answering.
- A dialog that is out of sight keeps `phase` at `starting`.

Reference: [`Polkit`](../reference/library/Polkit.md), [`PolkitRequest`](../reference/library/PolkitRequest.md), [`PolkitPhase`](../reference/library/PolkitPhase.md).
