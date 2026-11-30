# SessionAction

A struct of the `@atria` library, declared in `session.slint`.

An action and whether the machine lets the user take it.

```slint
import { SessionAction } from "@atria/session.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | [`SessionActionKind`](SessionActionKind.md) | The action this row is for; each action has one row. |
| `permission` | [`SessionPermission`](SessionPermission.md) | Whether the user may take it, and whether after a password. A blocked action (see `inhibitors`) is `authenticate`: `Session.perform` takes it after polkit's authentication. |
| `inhibitors` | \[[`SessionInhibitor`](SessionInhibitor.md)\] | The programs that block the action: logind's `block` locks (not `delay` ones, which only hold it up for a moment) whose `what` covers it, `shutdown` for power-off and reboot and `sleep` for suspend and hibernate, in the order logind lists them, at most 64. Log-out has none. While one is held logind doesn't answer `yes`, so `permission` is `authenticate`, and `Session.perform` asks polkit for its `-ignore-inhibit` action, which an ordinary user may take only after authenticating. |
