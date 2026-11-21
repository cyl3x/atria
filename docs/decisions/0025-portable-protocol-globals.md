# 0025. The portable Wayland protocol globals are one service on a connection of their own, bound only while used

Status: accepted

## Context

`Toplevels`, `Workspaces`, `Idle`, `Outputs`, `Clipboard`, `Capture`, `Gamma` and `InputMethod` rest on standard protocols and work on any compositor that has them. Compositors that send a lot (workspace changes on every update) must not wake a shell that shows none of it.

## Decision

- One service, `atria-protocols`, sits behind all eight globals, with one Wayland connection and one availability.
- The connection is never the UI thread's: the platform's queue belongs to Slint's event loop, and a service that bound protocols there would run its handlers on the UI thread. The service's queue is read on the services runtime through an async descriptor, with no thread of its own.
- The connection is made at start and reads the registry; it binds nothing. A protocol is bound, and its events followed, only while a counting window reads, asks or places something its global feeds ([0014](0014-lifetime-by-reference-work-by-use.md)).
- A global is `available` as soon as the compositor advertises its protocol, used or not, with `availability` `not-supported` when it does not. Its data flows only while used, and its lists stay empty until then. This keeps `if Toplevels.available: …` meaningful.
- The ext protocols come first, and the `wlr-*` ones only for what ext lacks (window state and control). Windows are joined from two protocols by application id and title; a window that does not pair is listed read-only.

## Consequences

- A shell that imports a global and shows nothing keeps no protocol bound and wakes for nothing.
- A bind makes the compositor send its whole state, which is what use pays for; the registry read is the only cost at rest.
- The join of windows is a heuristic that a protocol identifier would replace.

## Alternatives considered

- A connection per global: three times the sockets and round trips with no visible difference.
- Binding at start and subscribing on demand: a bound manager already sends its whole state.

See [Wayland platform](../development/wayland-platform.md).
