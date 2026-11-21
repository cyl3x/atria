# 0041. A call or an action counts its window until it is done

Status: accepted (amends [0014](0014-lifetime-by-reference-work-by-use.md))

## Context

Work follows use, and a hidden window does not use ([0014](0014-lifetime-by-reference-work-by-use.md)). Two things break at that edge:

- **A call to a hidden window.** A window switcher's handler reads the compositor's windows when a key binding calls it, and the window is hidden. No counting window keeps the list current, so the first Alt+Tab answers with an empty or stale list.
- **An action that its window hides after at once.** A screenshot tool sends `Capture.save` and hides in the same handler. The window no longer reads the still, so the service lets it go, and the window that hid never hears `saved`.

Both are a window that stops counting before the work it started is done.

## Decision

A call or an action counts its window until it is done.

- **A call to a hidden window** holds all the reads of the window (its presence flags too, but not its asks: an ask answers a binding, and the window counts its own once it shows), waits until each service whose demand that changed has delivered, and then runs the handler. The wait is bounded by 200 ms. The hold ends at the next settle after the commands the handler queued are applied, so a handler that shows its window causes no stop and no restart of the work. A window that is shown and not yet `Surface.visible` keeps the hold's count through its first settle: a reader in an `if` on `Surface.visible` isn't there before the second frame.
- **An action** holds what its window counted of that service until the service is quiet: it has handled the action and has no call or blocking job out that started after the action was sent: a call that lasts as long as a connection doesn't hold it. The bound is 30 s. Before the hold ends, the window gets the service's latest snapshot and the `changed` handlers it sets off run, so a chain of actions (save, then copy) sent from them keeps what the window counted.
- **Delivered** is the service's first snapshot after its demand changed; for a script global, its program's first output line after the start.
- **On a timeout** the work runs anyway with the data as it is, and a `warn!` names the service.
- A call that reaches only windows that count, and a window that is shown, add no hold and no wait. At rest nothing is held: the cost is zero.
- While the session is locked, a call reaches non-lock windows as before and holds nothing for them.

## Consequences

- `atria msg call` to a hidden window may take up to 200 ms longer when a service must start or catch up. The syntax is unchanged.
- A handler may read a service of a hidden window and find it current. A `Logic` window is for what must run while nothing asks, not for a reader that exists so a later call finds data.
- A call holds every global the hidden window references, not only the ones its handler reads, for the length of the call. A window that references a slow or heavy global (a script that prints late, the still of `Capture`) pays for it on every call. A script controls the wait through its first line, which any line, `{}` included, delivers; a window that shouldn't wait for a slow global leaves it to another window.
- An action's window keeps counting what it counted until the service is done, so a window may hide right after `Capture.save`.

## Alternatives considered

- A `Logic` reader per config: lives for ever, so it costs at rest.
- A static read set per handler, from the interpreter's own tree: weighed and not taken. It needs a large interpreter patch, and a sound one still waits for reads that reach the handler through change handlers.
- Waiting for a snapshot change: a snapshot that is current never changes, so every call would wait for the bound.
- Releasing an action's hold on a status named per action: a table per service, where `quiet` is generic.

See [concepts](../guide/concepts.md#counting-windows).
