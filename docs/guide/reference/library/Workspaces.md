# Workspaces

A global of the `@atria` library, declared in `workspaces.slint`.

The workspaces the compositor lists, on any compositor with `ext-workspace-v1`, from the
protocols service.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the compositor and the compositor has `ext-workspace-v1`; `availability` is `not-supported` when it hasn't. The list is empty while it isn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `workspaces` | `in` | \[[`Workspace`](Workspace.md)\] | Every workspace in the order the compositor announced them, which isn't sorted by name or number: a bar sorts what it shows. The `id`s stay put.<br><br>Kept current only while a counting window reads it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback activate(workspace-id: string)` | command | Asks the compositor to show the workspace `workspace-id`. The compositor decides; the list changes when it agreed. Does nothing for an `id` that isn't in the list. |

## Use

```slint
import { Workspaces } from "@atria/workspaces.slint";
```

Shown in `examples/features/workspaces`, `examples/features/protocol-availability`.

How-to: [Workspaces with their front window](../../how-to/workspaces.md).
