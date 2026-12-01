# Exec

A global of the `@atria` library, declared in `exec.slint`.

Runs commands. Stopping the service leaves what `shell` and `spawn` started running; under
systemd it outlives the shell in its scope.

## Queries

| Signature | Description |
|---|---|
| `pure callback result(id: string) -> ExecResult` | What the command started by the last `run` with this `id` did. The call is the request: the result is kept while a counting window's binding calls `Exec.result` with the id, and goes when none does; a `run` whose id nobody asks about still runs, and its result goes when it ends. The output is published once, when the command ends, not streamed, and the binding runs again when the answer changes.<br><br>The answer arrives later: until it does, this returns one whose fields are all zero, empty or false. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback run-attempt(id: string) -> ExecAttempt` | How the latest `run` call on this id went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback shell(command: string)` | command | Runs a shell command (`sh -c`) in the background as `spawn(["sh", "-c", command])` does: in a scope of its own under systemd, so an application started from a command string outlives a restart of the shell, and with an xdg-activation token for the window that called, so it gets focus. What it prints is dropped. Pass text from outside (a window title, a notification) as an argument of `spawn`, never inside `command`: the shell would run what it contains. |
| `callback run(id: string, command: string)` | command | Runs a shell command (`sh -c`) in the background and keeps what it did under `id`, for `result`: it gets the shell's environment without the variables of the shell's own systemd unit, and its stdin is closed. A `run` with an id whose command still runs replaces that id's result: the earlier command goes on, and its output is dropped. Text from outside (a window title, a notification) never goes into the command line: it is an argument of `spawn`. The attempt (`run-attempt`) of an id is `busy` while the command runs and `done` when it ended, whatever its exit code; it is `failed` when the command couldn't start, or is empty. The same command called again while it runs joins that run, and another command replaces it. A command's result is kept only while a window asks `result` with its id, so a window that wants it asks before the command ends. |
| `callback spawn(argv: [string])` | command | Starts a program in the background, without a shell: `argv[0]` is the program, looked up in the shell's `PATH`, and the rest its arguments, so nothing needs quoting.<br><br>An empty `argv` does nothing, and what the program prints is dropped. It keeps the shell's environment except the variables of the shell's own systemd unit (`NOTIFY_SOCKET`, `INVOCATION_ID` and the like). Under systemd it runs in a scope of its own (`app-atria-<program>-<pid>.scope`) with everything it starts, which outlives a restart of the shell's service; without a user manager it runs in the shell's service.<br><br>It gets an xdg-activation token for the window that called, in `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID` (not the shell's own), so the compositor opens its first window where the user was and a running application can raise its window. |

## Use

```slint
import { Exec } from "@atria/exec.slint";
```

Shown in `examples/cytria`, `examples/gnotria`, `examples/features/sources`.

How-to: [Running a command](../../how-to/commands.md).
