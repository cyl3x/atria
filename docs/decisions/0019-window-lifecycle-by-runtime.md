# 0019. The runtime owns a window's lifecycle, so configs animate and show windows without timers

Status: accepted

## Context

A window that fades in and out, opens while a condition holds, or closes on Escape needs the same glue in every config: an `open` flag set before the show, a timer that hides once the fade has played, a `changed` handler that shows a dialog from another window, an Escape scope. Each is easy to get wrong (a fade bound only to `shown` does not replay; a keyboard-exclusive window swallows keys during its own fade-out), and a hide by IPC skips the cleanup a button's handler did.

## Decision

The window carries its lifecycle in properties of `LayerWindow`, and the runtime holds the state (shown, lingering, hidden):
- `starts-hidden`: the window exists hidden until `Shell.show`, `Surface.show()` or IPC asks. It is read when the window is created.
- `linger`: a hide keeps the window mapped for this long, with `Surface.visible` false, so an exit animation plays. `Surface.visible` turns true one frame after the show, so the first frame always draws the hidden state. While lingering the window takes no keyboard or pointer input. A show during the linger cancels the unmap. `Surface.shown` keeps meaning "mapped".
- `hide-after`: hides the window this long after its last show, as `Shell.hide` does.
- `shown-while`: a bool the window binds (`shown-while: Pinentry.has-request;`). The runtime shows the window when it turns true and hides it when it turns false, through the same path as `Shell.show` and `Shell.hide`. Only changes count and the last command wins, so a window that hides itself while the condition holds stays hidden until it turns false and true again. A change tracker feeds it; nothing runs at rest.
- `callback shown();` and `callback hidden();`, declared by the config's component: `shown` runs before the first frame, `hidden` after the unmap, strictly alternating. They are events of the window, not IPC handlers.
- `escape-hides`: an Escape that reaches the window and that no element accepts hides it. A `LockWindow` never takes it.
- `group`: showing a window hides the other shown windows with the same group.

## Consequences

- A config states durations and conditions; it writes no timers or flags for visibility.
- IPC, the shell global, `shown-while` and the window itself share one show and hide path, so cleanup in `hidden` runs whichever way the window went.
- Callbacks a window does not declare cost nothing; the runtime asks the definition whether they exist.
- `atria check` warns about a `shown-while` on a window that starts shown (`shown-while-starts-shown`), where it does nothing.

## Alternatives considered

- A `showing` enum with three values: two behaviours do not need three states.
- Timers in the config: the traps above.

See [window behaviour](../guide/window-behaviour.md).
