# Session

A global of the `@atria` library, declared in `session.slint`.

The machine's power actions.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether logind can be asked; `actions` is empty while it can't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `actions` | `in` | \[[`SessionAction`](SessionAction.md)\] | Every action, once, in the order power-off, reboot, suspend, hibernate, log-out; the actions stay put.<br><br>Kept current only while a counting window reads it. |

## Queries

| Signature | Description |
|---|---|
| `pure callback action(kind: SessionActionKind) -> SessionAction` | The row of `Session.actions` for the action `kind`, answered in the frame from the state: a button reads its own action without searching the list. Before logind has answered, and while it can't be asked, the action is not permitted and has no inhibitors.<br><br>Answered at once from the service's latest state: a binding that calls this runs again at every new state.<br><br>A counting window that calls this reads `actions` too. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback perform(action-id: SessionActionKind)` | command | Asks logind to take the action `action-id`. Not checked against `actions`: logind decides, and an action it refuses is logged and does nothing. A blocked action (see `SessionAction.inhibitors`) asks polkit for `-ignore-inhibit`, by default the administrator's password, through the session's agent. |

## Use

```slint
import { Session } from "@atria/session.slint";
```

Shown in `examples/features/session`, `examples/cytria`, `examples/gnotria`, `examples/greeter` and 1 more.

How-to: [A greeter](../../how-to/greeter.md), [A power menu](../../how-to/power-menu.md).
