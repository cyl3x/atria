# Exec

A global of the `@atria` library, declared in `exec.slint`.

Runs commands and programs in the background. Stopping the service leaves what `shell` and
`spawn` started running; under systemd it outlives the shell in its scope.

## Queries

| Signature | Description |
|---|---|
| `pure callback result(id: string) -> ExecResult` | What the command started by the last `run` with this `id` did. The result is kept while a counting window's binding calls `Exec.result` with the id, and goes when none does; a `run` whose id nobody asks about still runs, and its result goes when it ends. It is published once, when the command ends, not streamed.<br><br>The answer arrives later: until it does, this returns one whose fields are all zero, empty or false. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback run-attempt(id: string) -> ExecAttempt` | How the latest `run` call on this id went: its `AttemptStatus` and, while it has `failed`, the `failure`. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback shell(command: string)` | command | Runs a shell command (`sh -c`) in the background, as `spawn(["sh", "-c", command])` does.<br><br>An application started from a command string gets a scope of its own under systemd, so it outlives a restart of the shell, and the xdg-activation token of the window that called, so it gets focus. An empty `command` does nothing, and what it prints is dropped. Pass text from outside (a window title, a notification) as an argument of `spawn`, never inside `command`: the shell would run what it contains. |
| `callback run(id: string, command: string)` | command | Runs a shell command (`sh -c`) in the background and keeps what it did under `id`, for `result`.<br><br>The command gets the shell's environment without the variables of the shell's own systemd unit, and its stdin is closed. Text from outside (a window title, a notification) never goes into the command line: pass it to `spawn`.<br><br>The attempt (`run-attempt`) of an id is `busy` while the command runs and `done` when it ended, whatever its exit code; `failed` when the command is empty or couldn't start. The same command called again while it runs joins that run. Another command replaces it: the earlier one goes on and its output is dropped. The result is kept only while a window asks `result` with the id, so ask before the command ends. |
| `callback spawn(argv: [string])` | command | Starts a program in the background, without a shell: `argv[0]` is the program, looked up in the shell's `PATH`, and the rest its arguments, so nothing needs quoting.<br><br>An empty `argv` does nothing, and what the program prints is dropped. It keeps the shell's environment except the variables of the shell's own systemd unit (`NOTIFY_SOCKET`, `INVOCATION_ID` and the like). Under systemd it runs in a scope of its own (`app-atria-<program>-<pid>.scope`) with everything it starts, which outlives a restart of the shell's service; without a user manager it runs in the shell's service.<br><br>It gets an xdg-activation token for the window that called, in `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID` (not the shell's own), so the compositor opens its first window where the user was and a running application can raise its window. |

## Use

```slint
import { Exec } from "@atria/exec.slint";
```

Shown in `examples/cytria`, `examples/gnotria`, `examples/features/sources`.

How-to: [Running a command](../../how-to/commands.md).
