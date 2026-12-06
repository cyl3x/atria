# A lock screen

To lock the session with a lock window on every output that shows PAM's question, takes the answer, and reports failures:

```slint
import { AttemptStatus, LayerWindow, LockWindow, Screen, SecretField } from "@atria/lib.slint";
import { Clock } from "@atria/clock.slint";
import { Lock, LockFailureReason, LockPhase } from "@atria/lock.slint";
import { Strings } from "@atria/strings.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    anchors: { top: true, right: true };
    background: #202020;
    Text { text: @tr("lock"); color: white; TouchArea { clicked => { Lock.lock(); } } }
}

export component Locker inherits LockWindow {
    // opaque: a transparent lock window would show the compositor's colour for an unpainted lock
    background: #101010;

    VerticalLayout {
        alignment: center;
        spacing: 6pt;
        Text { text: Screen.name; color: #bbbbbb; horizontal-alignment: center; }
        // PAM's own question, and what its modules said
        Text { text: Lock.prompt; color: white; horizontal-alignment: center; }
        for notice in Lock.notices: Text {
            text: notice.text;
            color: notice.error ? red : #bbbbbb;
            horizontal-alignment: center;
        }
        // a fingerprint reader or a key, running beside the password
        for method in Lock.methods: Text {
            text: method.label;
            color: #bbbbbb;
            horizontal-alignment: center;
        }
        Text {
            text: Lock.keyboard-elsewhere ? @tr("another program has the keyboard")
                : Lock.answer-attempt().status == AttemptStatus.busy ? @tr("checking")
                : Lock.has-retry-end ? @tr("try again in {}", Strings.duration(Clock.remaining(Lock.retry-end)))
                : Lock.answer-attempt().status == AttemptStatus.failed && Lock.answer-attempt().failure.reason == LockFailureReason.wrong-secret ? @tr("wrong password")
                : "";
            color: white;
            horizontal-alignment: center;
        }
        HorizontalLayout {
            alignment: center;
            SecretField {
                width: 160pt;
                color: white;
                // false while checking, in a wait after wrong answers, or while another client has the keyboard
                enabled: Lock.answerable;
                autofocus: true;
                // clears the field when the session is not locked
                key: Lock.phase == LockPhase.locked ? "" : "away";
                input-type: Lock.prompt-secret ? InputType.password : InputType.text;
                // an empty Return would count as a wrong password; drop the check for an account without one
                submitted(secret) => { if secret != "" { Lock.answer(secret); } }
            }
        }
    }
}
```

`settings.toml`, for a fingerprint reader beside the password:

```toml
# the typed method, asked of the PAM service `atria-lock`
[atria.lock.methods.password]
label = "Password"

# a passive method runs while locked, beside the password; a success unlocks
[atria.lock.methods.fingerprint]
label = "Fingerprint"
passive = true
pam-service = "atria-lock-fingerprint"
```

**Adapting it**
- To lock, call `Lock.lock()` from your window, `loginctl lock-session`, or [dim and lock when idle](idle.md). Declare a `LockWindow`: a lock is refused without one.
- To unlock, pass the typed text to `Lock.answer(text)`; PAM is the only unlock.
- To show what the service says, bind `Lock.prompt` (hidden while `prompt-secret`), `Lock.notices`, `Lock.methods`, `Lock.answer-attempt()` and `Lock.lock-attempt()`; `Lock.awaiting` says a method waits at a later question.
- To enable the field, bind `enabled: Lock.answerable` with no condition of your own, and tell the user when `Lock.keyboard-elsewhere` is true (typed text would go to that client) or `Lock.has-retry-end` is true (a wait after wrong answers; `Clock.remaining(Lock.retry-end)` counts it down).
- To add a fingerprint reader or a key beside the password, set `[atria.lock.methods.<id>]` in `settings.toml` as above.

**Traps**
- Keep `background` opaque: [`lock-transparent`](../lints.md#lock-transparent) warns about a transparent one.
- Leave `accepted` and `edited` of a `SecretField` to it: [`secret-field-handler-replaced`](../lints.md#secret-field-handler-replaced) warns about a handler there.
- A passive method's PAM stack must not use `pam_faillock`. The NixOS module installs the PAM services; [other distributions](../install-other-distributions.md) add them by hand.

Reference: [`Lock`](../reference/library/Lock.md), [`LockWindow`](../reference/library/LockWindow.md), [`SecretField`](../reference/library/SecretField.md), [`LockMethod`](../reference/library/LockMethod.md).
