# 0014. A service runs while a window references its global, its work runs while a counting window uses it

Status: accepted (amended by [0041](0041-a-call-or-an-action-counts-its-window.md))

## Context

Importing a global must not start a service forever, and a service nobody looks at must cost nothing. Two things differ: whether a service exists, and whether it does its costly work. Stopping a service when nothing reads it would also stop what has to outlive reading (the lock's inhibitor, an OSD's event source, services that only keybindings call).

## Decision

- **Lifetime by reference.** A service runs while a loaded window definition references its global (in bindings, handlers, aliases, or through a config global's code), or while the runtime needs it:
  - the lock, whenever the config has a `LockWindow` kind;
  - the compositor backend that supplies the focused output.
  A service shared by several globals (protocols, audio) runs while any of them is referenced.
- **Work by use.** A service's work runs only while a counting window reads, asks or places something of it. Counting windows are shown windows and `Logic` windows; while the session is locked, lock windows and `Logic` windows. What a `Logic` window holds (servers, agents, watchers) outlives a lock.
- **Reload.** The joined demand from before the window swap is held until after the new windows' first frames, then diffed. A service the new config still uses never stops, so bus names are not lost and a tray does not re-register.
- A UI-thread state machine per service (stopped, running, stopping) makes a start during a stop wait for the stop, so D-Bus names and sockets are never refused as in use.

## Consequences

- At rest the cost is zero; a panel that reopens does not reconnect or refill.
- The interpreter reports the globals each window definition references; a global reached only through an event handler must be exported so the runtime can connect it.
- A hidden window's reads do not count. Something that must work while hidden is placed in a `Logic` window ([0016](0016-activities-in-logic-windows.md)). A call or an action counts its window until it is done ([0041](0041-a-call-or-an-action-counts-its-window.md)).
- `atria msg why <Global>` says whether a service runs and which windows hold it.

## Alternatives considered

- Stop after a linger when unread: stops the lock, the events and the services only actions use.
- One level for both lifetime and work: either idle services keep working, or needed ones stop.

See [concepts](../guide/concepts.md) and [architecture](../architecture.md).
