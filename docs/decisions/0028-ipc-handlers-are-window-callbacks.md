# 0028. IPC handlers are public callbacks of the config's windows; an answer may be deferred; `msg call` is the portal's chooser

Status: accepted

## Context

Keybindings, scripts and other programs need to reach the running shell and ask it to do something the config defines, such as toggling a panel or choosing a screen-share target.

## Decision

- `atria msg call NAME [ARG…]` calls the public callback `NAME` of each kind of window that declares it, hidden windows included. A per-output kind is called in its window on the focused output, else its first. Arguments are text, converted to the callback's parameter types (`string`, `int`, `float`, `bool`); a wrong count or a value that does not convert is an error. A return value comes back as text.
- A compositor binding reaches every config, because the runtime listens for binding events whether or not the config imports a compositor global.
- A handler may defer its answer. `Ipc.defer()` returns the call's id inside the handler; `Ipc.reply(id, value)` and `Ipc.fail(id, message)` answer it from anywhere. The call lives in a table on the UI thread and ends on an answer, on its window being dropped (the client gets an error), or on the client leaving; nothing waits on the UI thread.
- The screen-share chooser is a handler of the running shell. `atria msg call screencast-chooser` is the portal's `chooser_cmd`: the handler defers, and the window answers `Monitor: <output>` or `Window: <id>`, or nothing to decline. Window ids are `Toplevels` ids, which the portal and `Capture` both take.

## Consequences

- A handler's name is the config's; there is no fixed chooser program.
- A value prints as is, an empty one prints nothing, and a failed call prints an error on stderr and nothing on stdout, which the portal reads as declined. A shell that is not running makes `msg` exit with an error and an empty stdout, so the share is declined rather than hung.
- The portal blocks while the chooser runs, so the answer has no timeout of ours.
- A script that waits uses `atria msg call`, not a raw socket: a half-closed client counts as gone.

## Alternatives considered

- A fixed `atria choose` subcommand: it would be `msg call` with a fixed name.
- A pure-callback return only: a chooser is finished by the user seconds after it starts.

See [reference: IPC](../guide/reference/ipc.md).
