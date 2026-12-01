# Show a call's progress and failure

To show that a call is under way and why it failed, read the global's `<action>-attempt(target)` beside the control that makes the call:

```slint
import { AttemptStatus, LayerWindow, Lists } from "@atria/lib.slint";
import { Network, NetworkAttempt, NetworkFailureReason } from "@atria/network.slint";

export component Connections inherits LayerWindow {
    namespace: "connections";
    VerticalLayout {
        for saved in Network.saved-connections: row := HorizontalLayout {
            property <NetworkAttempt> attempt: Network.set-active-attempt(saved.id);
            property <bool> active: Lists.count-network-active-connection(Network.active-connections, [Lists.equals("id", saved.id), Lists.equals("state", "activated")]) > 0;
            Text {
                text: @tr("{}: {}", saved.name, row.active ? @tr("on") : @tr("off"));
                TouchArea {
                    accessible-role: button;
                    accessible-label: saved.name;
                    clicked => { Network.set-active(saved.id, !row.active); }
                }
            }
            if row.attempt.status == AttemptStatus.busy || row.attempt.status == AttemptStatus.waiting: Text { text: "…"; }
            if row.attempt.status == AttemptStatus.failed: Text {
                text: row.attempt.failure.reason == NetworkFailureReason.no-secrets ? @tr("Needs its password") : row.attempt.failure.detail;
            }
        }
    }
}
```

**Adapting it**
- To find the calls that have one, look for `-attempt` callbacks on the global's reference page, such as `Network.set-active-attempt`, `Bluetooth.set-connected-attempt` and `Capture.save-attempt`.
- To show progress, test `status` for `busy` (and `waiting`, while the service is away).
- To show a failure, decide on `failure.reason` and show `failure.detail` to a person. Write the last arm as a catch-all: a service may add reasons ([`AttemptStatus`](../reference/library/AttemptStatus.md)).
- To show a state that outlasts the call, read it from the service (`active` here); the attempt shows what the last call did.

**Setters and commands.** The reference pages' Kind column says which an action is. A setter sets a target's value: a newer call replaces one that hasn't ended. A command does something once per call: an identical call while one is under way joins it, unless the command repeats.

**Traps**
- Call `-attempt` in a binding, in the row's own property, not in a handler.

Reference: [`AttemptStatus`](../reference/library/AttemptStatus.md), [`Network`](../reference/library/Network.md); more in [wifi](wifi.md), [concepts](../concepts.md#the-five-verbs) and [decision 0043](../../decisions/0043-attempts-track-what-a-call-did.md).
