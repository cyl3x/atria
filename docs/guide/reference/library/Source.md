# Source

A struct of the `@atria` library, declared in `sources.slint`.

Something to read a value from. Two equal ones are one source.

```slint
import { Source } from "@atria/sources.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `command` | `string` | A shell command (`sh -c`) whose output, trimmed, is the value. Text from outside (a window title, a notification) goes into `input`, never into the command line. |
| `file` | `string` | A regular file whose contents, trimmed, are the value; read instead of running `command`. A leading `~/` is the home directory (`$HOME`); no other expansion. A named pipe, a device and a directory are refused. A file that isn't there is read once it appears, even under a directory that isn't there yet; `watch` isn't needed for that. |
| `interval` | `duration` | How often it's read again, at the multiples of the interval on the wall clock (so reads share wakeups with other timers, and a refresh doesn't move them); zero reads it once, and again on `Sources.refresh`. |
| `watch` | `bool` | Reads `file` again when it changes (inotify on its directory, so a file replaced by a rename counts), without polling; `interval` still applies beside it, if set. Only regular files announce changes: the kernel doesn't for `/proc` and `/sys`, which need an `interval`. |
| `follow` | `bool` | Keeps `command` running and takes every line it prints as the new value. |
| `input` | `string` | Text for the command's stdin, which is closed after it. Unlike the command line, stdin can't be read through `/proc`, so it is where a secret goes; it is never logged. |
