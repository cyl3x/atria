# ExecResult

A struct of the `@atria` library, declared in `exec.slint`.

How a command that `run` started ended and what it wrote. The values are those of the last call:
empty until it ends.

```slint
import { ExecResult } from "@atria/exec.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `exit-code` | `int` | The exit code; 0 when a signal ended it, and 127 when `sh` could not be started or waited for. |
| `signal` | `int` | The number of the signal that ended it; 0 when it exited. |
| `stdout` | `string` | The last 16 KiB or less of what it wrote to stdout, from the start of a line unless that is one long line, without trailing whitespace. |
| `stderr` | `string` | The last 16 KiB or less of what it wrote to stderr, from the start of a line unless that is one long line, without trailing whitespace; the OS error when `sh` could not be started or waited for. |
