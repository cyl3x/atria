# 0046. The protocols service backs `Compositor` where no IPC compositor answers

Status: accepted (amends [0024](0024-compositor-backend-per-compositor.md) and [0025](0025-portable-protocol-globals.md))

## Context

A bar written for `Compositor` ran on sway, Hyprland and niri only. On any other compositor with layer shell the guide sent authors to `Toplevels` and `Workspaces`, which name the same facts differently, so a config was written twice. Five globals listed windows and three listed workspaces.

## Decision

- **A fourth backend.** `Protocols` declares `Compositor` and projects its toplevel book and its workspaces onto it. Hyprland's backend serves a session where its instance is live, niri's where its socket is, sway's where `$SWAYSOCK` names a socket, the protocols' otherwise. The services that don't serve the session declare their own global alone.
- **What it fills.** Windows from the joined book (the `ext-foreign-toplevel-list` identifier, application id, title, output, activated, fullscreen, minimized) and workspaces from `ext-workspace`. No protocol says which workspace a window is on or where it is, so `workspace-id` is empty, `has-workspace-index` false, the geometry 0, `visible` false, `windows-of` and `front-of` empty, and there are no keyboard layouts.
- **Minimize.** `CompositorWindow.minimized` and `Compositor.set-minimized` are new. They act through `wlr-foreign-toplevel-management`; on sway, Hyprland and niri `minimized` is false and the setter does nothing.
- **Six portable globals.** `Toplevels` and `Workspaces` are removed with their structs. A bar or a switcher reads `Compositor`.
- **At rest:** the protocols' `Compositor` is bound by reference like their other globals, so a config that imports no protocol global keeps no connection. A window action with no window reading the lists binds its protocol until the protocol's first state has arrived (2 s at most), then sends it or drops a target that isn't there. With only `Compositor.workspaces` read, a window's title changing publishes nothing.
- **Unchanged:** the connection, the join of the two window protocols and binding only while a counting window reads or asks ([0025](0025-portable-protocol-globals.md)). `Compositor.windows` is bound when read, with the toplevels; `Compositor.workspaces` with the workspaces, the toplevels (the focused output) and the outputs (the area's size).
- **The chooser.** It answers the portal with a window's `ext-foreign-toplevel-list` identifier, which niri's IPC and sway before 1.11 don't give, so their `Compositor.windows` ids can't serve. It lists `Capture.windows` (`id`, `app-id`, `title`): the windows a capture can target, from the toplevel book the capture already holds; a window without a list identifier is left out.

## Consequences

- A config written for `Compositor` runs on every compositor with layer shell, with less where the protocols say less.
- Nothing is added at rest: no extra connection, and nothing is bound until a window reads or an action waits for its target.
- Breaks: `Toplevels`, `Workspaces`, `Toplevel` and `Workspace` are removed; `Compositor` gains `minimized` and `set-minimized`, `Capture` gains `windows`.

## Alternatives considered

- A backend crate of its own over a second connection: a second socket and join for the same data.

See [compositors](../guide/compositors.md).
