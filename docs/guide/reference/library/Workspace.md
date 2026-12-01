# Workspace

A struct of the `@atria` library, declared in `workspaces.slint`.

One workspace.

```slint
import { Workspace } from "@atria/workspaces.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The workspace's identifier: the compositor's own, or a made-up one where it sends none. |
| `name` | `string` | Its name. |
| `has-number` | `bool` | Whether `number` is known. |
| `number` | `int` | The first coordinate `ext-workspace-v1` gives it, `None` where it has none. |
| `has-output` | `bool` | Whether `output` is known: the workspace belongs to a group that has an output. |
| `output` | `string` | The name of the first output of the workspace's group, such as `HDMI-A-1`. |
| `active` | `bool` | Whether the workspace is the one shown (on its output, where each has its own). |
| `urgent` | `bool` | Whether something in the workspace asks for attention. |
| `hidden` | `bool` | Whether the compositor leaves the workspace out of its own workspace UI. |
