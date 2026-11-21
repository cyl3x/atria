# 0010. A service declares its work as keyed items, reconciled to a fixed point

Status: accepted

## Context

Timers, watchers, agents and followed programs start and stop with demand. Done by hand, each service repeats the diffing and forgets a stop.

## Decision

- `work_for(&demand)` returns the work the service does now, as items. Each has a kind (`source`, `stream`, `every`, `held`, `process`), a static name, a key and params. It is pure: it reads the demand and the actor's fields, never the clock, so a deadline comes from a field.
- The runtime calls it after the start, after every handler and every demand change, and again after any start, stop or update changed the state, until the work settles (at most eight rounds, then a warning). New items start, gone items stop, kept items take their new params in place, so a slider at sixty updates a second restarts nothing. Every started item gets its stop.
- A `source` or `stream` is poll-shaped: it keeps its waker in itself (`poll_recv`, the mirror's `poll_changed`, a file watch), because a future made anew at each wake loses its waker. Items are polled fairly, so a busy one cannot starve the rest.
- Slow calls go out through `ctx.spawn` or `ctx.spawn_in(lane, call, on_done)` and come back as handlers. Calls to one target run one at a time, and a newer call replaces the one that waits; calls to other targets run at once. A slow peer never holds the actor.
- An item's `Recovery::Backoff` error backs off that item alone.

## Consequences

- A service's idle state is the empty work set; nothing wakes at rest.
- Handlers are never capturing closures: what an item needs is in its key, its params or the actor.
- Tests are table tests of `work_for` and direct handler calls.

## Alternatives considered

- Each service starts and stops its own timers and watchers: the stop is forgotten and the diffing is repeated.

See [services](../development/services.md).
