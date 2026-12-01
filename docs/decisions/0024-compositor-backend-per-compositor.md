# 0024. One `Compositor` global with a backend per compositor; what is specific keeps the compositor's name

Status: accepted

## Context

The Wayland protocols give a bar its toplevels, workspaces, idle and outputs on any compositor, but no protocol says which window is on which workspace, where it is, or focuses a window by an id the shell knows. Those facts come from each compositor's own IPC. A global per compositor would make every config be written once per compositor.

## Decision

- One `Compositor` global has one shape everywhere: `windows` (id, app id, title, workspace, output, focused, urgent, floating, fullscreen, geometry), `workspaces` with their front window, keyboard layouts, and actions to focus, close, move, fullscreen and switch workspaces.
- `atria-compositor` defines the shape and the commands; a backend crate (`atria-sway`, `atria-hyprland`, `atria-niri`) projects its compositor's state to it. The runtime registers the service of the session's compositor: Hyprland's when its instance is live, niri's when its socket is, sway's otherwise. Where none answers, the global is unavailable with its reason.
- Each backend speaks its compositor's IPC with a small client of its own on the services runtime, with one connection for requests and one for events, so no hidden runtime or thread starts.
- What only one compositor has keeps its name: `Sway` keeps the scratchpad, binding modes and marks, `Niri` the overview.
- Ids are strings, so each compositor keeps its own; a window's id is its `ext-foreign-toplevel-list` identifier where the compositor gives one.

## Consequences

- A config that uses `Compositor` runs on each supported compositor.
- A new compositor is a new backend crate; the global and the configs do not change.
- A backend's types fall back per field where its compositor varies, so one unknown value does not fail a whole tree.

## Alternatives considered

- A compositor trait with composable backends under each global: more machinery than one shape needs.
- An IPC crate from the ecosystem: its types are strict where the compositors vary, and one of them runs its own reactor thread.

See [compositors](../guide/compositors.md).
