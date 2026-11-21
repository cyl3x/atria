# 0034. A greeter is a config under greetd; the runtime quits once greetd accepts a session

Status: accepted

## Context

A login screen is a shell with one purpose. Writing it as a second program would repeat the runtime.

## Decision

- A greeter is a config run by the runtime under greetd, using the `Greetd` global: begin a login, answer a question, start a session, cancel. The service speaks greetd's protocol on `$GREETD_SOCK` on the services runtime and drives the PAM conversation. Without a socket it is unavailable for good.
- Users and sessions are read from the system, not given to the config: users from `/etc/passwd` in the uid range of `login.defs` with a real shell, sessions from `wayland-sessions/*.desktop` in the XDG data directories.
- Once greetd accepted a session, the service asks the runtime to quit, as `atria msg quit` does. The greeter's wrapper ends the compositor when the runtime exits, so greetd starts the session at once. A failing runtime makes the wrapper fall back to a text greeter.
- The greeter remembers the last user and a session per user (the 16 most recent), in `$XDG_STATE_HOME/atria/greetd.json`, written atomically and synced after greetd accepted the session and before `started` is published. `GreetdUser.last-session` lets a config preselect in a few declarative lines; `Greetd.start(session-id, remember)` with `remember` false changes nothing.
- A secret never enters the service's state, and the service's own copies are wiped ([0032](0032-secrets-wiped.md)).

## Consequences

- A greeter needs no code for readiness or exit, so none can forget it.
- The runtime stays compositor-independent: ending the compositor is the wrapper's job.
- A user or session added while the greeter shows appears after its restart.

## Alternatives considered

- A greeter binary of its own: the runtime would be written twice.
- A `changed` handler in the config that quits: the compiler cannot check it, and a config that fails to compile would never quit.
