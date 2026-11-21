# 0001. UI on the main thread, services on one runtime, PipeWire on its own thread, one process

Status: accepted

## Context

A shell has a UI that must not stall and services that talk to many slow peers (D-Bus, sockets, sysfs). The first frame and the idle cost depend on how many processes and runtimes that takes.

## Decision

- The UI runs on the main thread: Slint, the Wayland platform and the windows.
- Every async service runs on one current-thread tokio runtime on a thread of its own (the services thread). Actors share it through a `LocalSet`, so nothing a service holds has to be `Send`.
- PipeWire runs on its own thread, because libpipewire has its own loop and its objects stay on it.
- All of it is one process. Messages between the threads are plain data: snapshots a service publishes, and actions and demand the UI thread sends.

## Consequences

- The first frame waits for no daemon, and there is one runtime and one heap.
- A failing service is caught and restarted in the process ([0002](0002-panic-unwind-and-recovery-classes.md)); a panic on the UI thread ends the process, and the session's service manager restarts it.
- Blocking work never runs on either thread: it goes through the counted blocking helper ([0037](0037-self-reported-numbers.md)).
- A service cannot be given more isolation than a thread has; work that can hang or leak runs in a helper process ([0013](0013-killable-helper-processes.md)).

## Alternatives considered

- A services daemon and a UI process over a socket: more robust against UI crashes, but it adds serialization, a second runtime, a second heap and a startup order.
- A process per surface: each would compile its part of the config and hold its own GL context, and every update would reach every process.

See [architecture](../architecture.md).
