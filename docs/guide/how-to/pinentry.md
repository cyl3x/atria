# A passphrase dialog

To answer GnuPG's passphrase and PIN questions in the shell instead of in a window of another program:

```slint
import { Armed, AttemptStatus, KeyboardFocus, Layer, LayerWindow, Logic, SecretField } from "@atria/lib.slint";
import { Pinentry, PinentryAgent, PinentryMode } from "@atria/pinentry.slint";

export component Agents inherits Logic {
    // gpg-agent's pinentry program reaches the shell while this exists
    PinentryAgent { }
}

export component PinentryDialog inherits LayerWindow {
    namespace: "pinentry";
    layer: Layer.overlay;
    keyboard-focus: KeyboardFocus.exclusive;
    starts-hidden: true;
    shown-while: Pinentry.has-request;
    background: #303030;
    width: 380px;
    height: 200px;

    armed := Armed { key: Pinentry.request.id; }

    VerticalLayout {
        padding: 6pt;
        spacing: 6pt;
        Text { text: Pinentry.request.title; color: white; }
        Text { text: Pinentry.request.description; color: #bbbbbb; wrap: word-wrap; }
        // a request that did not come through gpg-agent says so
        if !Pinentry.request.has-requested-by: Text { text: @tr("not asked by gpg-agent"); color: red; }
        if Pinentry.answer-attempt(Pinentry.request.id).status == AttemptStatus.busy: Text { text: @tr("checking"); color: white; }
        // what gpg-agent said for this prompt, such as a refused passphrase
        if Pinentry.request.error != "": Text { text: Pinentry.request.error; color: red; }
        if Pinentry.request.mode == PinentryMode.pin: SecretField {
            color: white;
            autofocus: true;
            // gpg asks again after a wrong passphrase: a new id clears the field
            key: Pinentry.request.id;
            // not while gpg-agent checks the last answer
            enabled: armed.armed && Pinentry.answer-attempt(Pinentry.request.id).status != AttemptStatus.busy;
            submitted(secret) => { Pinentry.answer(Pinentry.request.id, secret, "", false); }
        }
        if Pinentry.request.mode != PinentryMode.pin: Text {
            text: @tr("OK");
            color: armed.armed ? white : gray;
            TouchArea { clicked => { if armed.armed { Pinentry.confirm(Pinentry.request.id, true); } } }
        }
        if Pinentry.request.cancel-offered: Text {
            text: @tr("cancel");
            color: #bbbbbb;
            TouchArea { clicked => { Pinentry.cancel(Pinentry.request.id); } }
        }
    }
}
```

**Adapting it**
- To receive requests, place `PinentryAgent {}` in a `Logic` window and set gpg-agent's `pinentry-program` to `pinentry-atria`.
- To answer by `mode`: `pin` with `Pinentry.answer`; `confirm` and `message` with `Pinentry.confirm(id, true)` (and `false` for the third button where `has-not-ok-label`); `Pinentry.cancel` where `cancel-offered`.
- To use gpg's wording, show `request.prompt` and the button labels, and use your own where one is empty.
- For a wrong passphrase, show `request.error` and clear the field when `request.id` changes (`SecretField.key`).
- For a new passphrase (`has-repeat-prompt`), pass both fields to `answer`; with `has-quality-bar`, call `check-quality` when the field changes and show `quality`.
- To offer saving the passphrase, show a choice while `store-offered` and pass it as `store`.
- To show who asked, use `requested-by` while `has-requested-by`.

**Traps**
- A request without `has-requested-by` did not come through gpg-agent: anything of the user's can ask, so say so in the dialog.
- The dialog takes the keyboard, so [`Armed`](consent.md) with `key` set to the request id keeps a stray key from answering.
- A call takes the request id and does nothing for another.

Reference: [`Pinentry`](../reference/library/Pinentry.md), [`PinentryRequest`](../reference/library/PinentryRequest.md), [`PinentryMode`](../reference/library/PinentryMode.md).
