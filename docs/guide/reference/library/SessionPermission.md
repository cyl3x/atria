# SessionPermission

An enum of the `@atria` library, declared in `session.slint`.

Whether the machine lets the user take an action, from logind's answer to its `Can…` call:
`yes` is `yes`; `challenge` (polkit would ask), and the answers of an action a lock blocks
(`inhibitor-blocked`, `challenge-inhibitor-blocked`), are `authenticate`; `no`, `na` (the
hardware doesn't support it) and any other word are `no`. `log-out` has no `Can…` call: it is
`yes` when logind knows the shell's session, since polkit lets a user end their own session, and
`no` otherwise.

```slint
import { SessionPermission } from "@atria/session.slint";
```

## Values

- `no`: Not at all: logind said `no` or `na`, or says something this doesn't know.
- `authenticate`: After polkit's authentication, which the session's agent asks for (a password): logind said `challenge`, or a block lock holds the action back.
- `yes`: At once, without a password.
