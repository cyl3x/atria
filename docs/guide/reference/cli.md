# Command line

Generated from the command's definition: the `--help` of `atria` and of each subcommand, in the order the program lists them, and the help of `pinentry-atria`.

## Stability

From 1.0 on, a change to what is stable is a major version.

- **Stable:** `--config` and `--hot`, and `atria msg` with `reload`, `quit`, `version`, `show`, `hide`, `toggle`, `list` (with `--json` and `--names`), `status` (with `--json`) and `call` (with `--timeout`), with the exit codes 0 to 3 listed under `atria msg`. Their output on stdout is for scripts; what goes to stderr is for people.
- **Not promised:** `atria msg stats` and `atria msg why` and their JSON, `atria msg tree`, `atria msg elements` (test mode), `atria docs`, `atria report`, and the output of `check`.
- **The protocol** behind `msg`, with its error codes, is on [the IPC page](ipc.md).

## Key bindings: `nop atria …`

On sway, `bindsym … nop atria WORDS` hands `WORDS` to the shell without starting a process. The words are those of `atria msg`, split at whitespace (no quoting: an argument can't contain a space; `--output NAME` or `--output=NAME` may stand anywhere after `show`, `hide` or `toggle`, and `msg`'s other options aren't taken):

| Words | Does |
|---|---|
| `reload` | Reloads the config and `settings.toml`. |
| `quit` | Quits the shell. |
| `show NAMESPACE [ARGUMENT] [--output NAME]` | Shows a window that starts hidden, handing it the argument as `Surface.argument`; with `--output`, the instance of a per-output window on that output. |
| `hide NAMESPACE [--output NAME]` | Hides it, or the instance on that output. |
| `toggle NAMESPACE [--output NAME]` | Shows it if hidden, hides it otherwise, or does that to the instance on that output. |
| `call NAME [ARG…]` | Calls the handler `NAME` with the arguments as strings. The call doesn't wait: a handler that defers its answer (`Ipc.defer`) is not waited for. |

`list`, `stats` and `status` are accepted and answer nothing a binding can see. A line that is none of these is logged and ignored, as is a request that fails (an unknown window or handler): there is no one to tell. `atria msg` works on every compositor, and these words are stable like `msg`'s.


## `atria`

```text
Runs a shell config written in Slint, or sends a command to the running one.

Commands under `msg` ask the running shell; the others work without one.

Usage: atria [OPTIONS]
       atria <COMMAND>

Commands:
  msg          Send a command to the shell running on $WAYLAND_DISPLAY
  check        Check a config without running it: it compiles, its settings fit, it has a window
  report       Print the facts for a bug report as Markdown: versions, session, config check, the running shell's state and recent warnings. Review it before sharing
  docs         Write the generated reference pages (the `@atria` library, the command line, the lints) as Markdown, or the library's `.slint` files for an editor
  completions  Print a completion script for a shell (static: subcommands and options, not handler names)
  help         Print this message or the help of the given subcommand(s)

Options:
      --config <DIR>
          The config: shell.slint and what it imports [default: $XDG_CONFIG_HOME/atria, or ~/.config/atria]

      --hot
          Reload when the config or settings.toml changes on disk [default: off, reload with `atria msg reload`]

      --renderer <RENDERER>
          How the windows draw; with `gpu`, `check` skips the lints of what only the GPU renderer draws

          Possible values:
          - software: Slint's software renderer into `wl_shm` buffers
          - gpu:      FemtoVG over EGL, software where EGL fails
          
          [env: ATRIA_RENDERER]
          [default: software]

      --input-method <METHOD>
          Whether the `InputMethod` global may read and write the text fields of other applications

          Possible values:
          - off:    Never
          - touch:  While a window places an `InputMethodKeyboard` and the seat has a touch device
          - always: Whenever a window places an `InputMethodKeyboard`
          
          [env: ATRIA_INPUT_METHOD]
          [default: off]

  -h, --help
          Print help (see a summary with '-h')

  -V, --version
          Print version

The log levels come from the environment variable RUST_LOG (default: info); see docs/guide/reference/environment.md.
```

### `atria msg`

```text
Send a command to the shell running on $WAYLAND_DISPLAY

Usage: atria msg <COMMAND>

Commands:
  reload       Reload the config and settings.toml
  quit         Quit the shell
  version      Print the running shell's version and protocol number
  show         Show a window that starts hidden
  hide         Hide a window that starts hidden
  toggle       Show a window that starts hidden if it's hidden, hide it otherwise
  list         List the handlers and windows that start hidden the shell has
  stats        Print the shell's own numbers: memory, the config's cost, windows, services, caches
  status       Print what each service is doing: its state and since when, restarts, the last error, what it waits for, and whether it runs and the loaded config imports it
  why          Print why the service behind a global runs or doesn't: which of the config's windows reference the global, what each shown window and `Logic` reads, asks and places of it, and which work items of the service run
  action       Send an internal action of the service behind a global, one no window's callback sends
  elements     List the accessible elements of a window's Slint tree: for end-to-end tests and for debugging a selector. Needs a shell started with `ATRIA_TEST_MODE=1`
  tree         Print the element tree of the windows: every element's type, `id`, layout kind, geometry in logical units relative to the window's surface, and opacity, as the shell lays it out now. Works outside test mode. Typed text, text content and accessible values are left out; accessible labels are shown, and a label can carry data such as a notification's summary or a window's title: read the dump before sharing it
  test-events  Print the events the shell recorded after number SEQ: for end-to-end tests. Needs a shell started with `ATRIA_TEST_MODE=1`
  call         Call a handler: a public callback of the config's windows (see `list`)
  help         Print this message or the help of the given subcommand(s)

Options:
  -h, --help
          Print help

Exit codes:
  0  done
  1  the shell refused: unknown name, wrong arguments, a handler that failed
  2  wrong command line
  3  no shell reachable, or no answer within 5 s
```

#### `atria msg reload`

```text
Reload the config and settings.toml

Usage: atria msg reload

Options:
  -h, --help
          Print help
```

#### `atria msg quit`

```text
Quit the shell

Usage: atria msg quit

Options:
  -h, --help
          Print help
```

#### `atria msg version`

```text
Print the running shell's version and protocol number

Usage: atria msg version

Options:
  -h, --help
          Print help
```

#### `atria msg show`

```text
Show a window that starts hidden

Usage: atria msg show [OPTIONS] <NAMESPACE> [ARGUMENT]

Arguments:
  <NAMESPACE>
          The window's layer-shell namespace

  [ARGUMENT]
          What the window reads as `Surface.argument`, such as the panel's tab

Options:
      --output <OUTPUT>
          Only the instance on this output, for a `per-output` window

  -h, --help
          Print help
```

#### `atria msg hide`

```text
Hide a window that starts hidden

Usage: atria msg hide [OPTIONS] <NAMESPACE>

Arguments:
  <NAMESPACE>
          The window's layer-shell namespace

Options:
      --output <OUTPUT>
          Only the instance on this output, for a `per-output` window

  -h, --help
          Print help
```

#### `atria msg toggle`

```text
Show a window that starts hidden if it's hidden, hide it otherwise

Usage: atria msg toggle [OPTIONS] <NAMESPACE>

Arguments:
  <NAMESPACE>
          The window's layer-shell namespace

Options:
      --output <OUTPUT>
          Only the instance on this output, for a `per-output` window

  -h, --help
          Print help
```

#### `atria msg list`

```text
List the handlers and windows that start hidden the shell has

Usage: atria msg list [OPTIONS]

Options:
      --json
          Print the answer as JSON

      --names
          Print the handler names, one per line

  -h, --help
          Print help
```

#### `atria msg stats`

```text
Print the shell's own numbers: memory, the config's cost, windows, services, caches.

Costs nothing while nobody asks: the shell counts frames, updates and what each service spends as plain integers, and reads `/proc` and the allocator only for this request.

Usage: atria msg stats [OPTIONS]

Options:
      --json
          Print the answer as JSON

      --watch
          Ask again every second, like `top`, until interrupted, with the services' costs per second since the last answer. With `--json`, one line each

      --sample <SECONDS>
          Audit the services: ask now and again after this many seconds, print each service's costs per minute over the interval and flag what is over the idle budgets (a recurring blocking job above 5 ms, many wakeups, CPU nothing shown explains, CPU no service owns). Leave the shell idle meanwhile

  -h, --help
          Print help (see a summary with '-h')
```

#### `atria msg status`

```text
Print what each service is doing: its state and since when, restarts, the last error, what it waits for, and whether it runs and the loaded config imports it.

One line per service, from what the shell already holds: nothing is measured.

Usage: atria msg status [OPTIONS]

Options:
      --json
          Print the answer as JSON

  -h, --help
          Print help (see a summary with '-h')
```

#### `atria msg why`

```text
Print why the service behind a global runs or doesn't: which of the config's windows reference the global, what each shown window and `Logic` reads, asks and places of it, and which work items of the service run.

From what the shell already holds: nothing is measured.

Usage: atria msg why [OPTIONS] <GLOBAL>

Arguments:
  <GLOBAL>
          The global, as the config names it: `Network`

Options:
      --json
          Print the answer as JSON

  -h, --help
          Print help (see a summary with '-h')
```

#### `atria msg action`

```text
Send an internal action of the service behind a global, one no window's callback sends.

Arguments are text, converted to the action's parameter types.

Usage: atria msg action <GLOBAL> <ACTION> [ARG]...

Arguments:
  <GLOBAL>
          The global, as the config names it: `Network`

  <ACTION>
          The action's name, such as `reconnect`

  [ARG]...
          Its arguments, passed as strings. Everything after the action counts, dashes included

Options:
  -h, --help
          Print help (see a summary with '-h')
```

#### `atria msg elements`

```text
List the accessible elements of a window's Slint tree: for end-to-end tests and for debugging a selector. Needs a shell started with `ATRIA_TEST_MODE=1`

Usage: atria msg elements [OPTIONS] <NAMESPACE>

Arguments:
  <NAMESPACE>
          The windows' layer-shell namespace

Options:
      --id <ID>
          Only the element whose `accessible-id` is exactly this

      --label <LABEL>
          Only elements whose accessible label is exactly this

      --role <ROLE>
          Only elements with this accessible role (`button`, `text`, `text-input`, `list-item`, …)

      --output <OUTPUT>
          Only the window on this output

      --json
          Print the elements as JSON

  -h, --help
          Print help
```

#### `atria msg tree`

```text
Print the element tree of the windows: every element's type, `id`, layout kind, geometry in logical units relative to the window's surface, and opacity, as the shell lays it out now. Works outside test mode. Typed text, text content and accessible values are left out; accessible labels are shown, and a label can carry data such as a notification's summary or a window's title: read the dump before sharing it.

A layout's `alignment`, `padding` and `spacing` are compiled into the children's geometry: read them from the children's positions and the parent's layout kind.

Usage: atria msg tree [OPTIONS] [NAMESPACE]

Arguments:
  [NAMESPACE]
          The windows' layer-shell namespace; every window when left out. A hidden window is listed without its elements

Options:
      --output <OUTPUT>
          Only the window on this output

      --json
          Print the tree as JSON

  -h, --help
          Print help (see a summary with '-h')
```

#### `atria msg test-events`

```text
Print the events the shell recorded after number SEQ: for end-to-end tests. Needs a shell started with `ATRIA_TEST_MODE=1`

Usage: atria msg test-events [OPTIONS]

Options:
      --after <AFTER>
          The last number already seen; all events when 0
          
          [default: 0]

      --json
          Print the events as JSON

  -h, --help
          Print help
```

#### `atria msg call`

```text
Call a handler: a public callback of the config's windows (see `list`).

Arguments are text, converted to the handler's parameter types.

A handler may answer later (a picker waits for the user): the command then waits for the answer, as long as it takes unless `--timeout` says otherwise, and Ctrl-C cancels it in the shell too.

Usage: atria msg call [OPTIONS] <NAME> [ARG]...

Arguments:
  <NAME>
          The handler's name (see `atria msg list`)

  [ARG]...
          Its arguments, passed as strings. Everything after the name counts, dashes included

Options:
      --timeout <SECONDS>
          Give up waiting for a deferred answer after this many seconds (exit code 3); wait without limit when left out. A handler that answers at once is limited to 5 s

  -h, --help
          Print help (see a summary with '-h')
```

### `atria check`

```text
Check a config without running it: it compiles, its settings fit, it has a window

Usage: atria check [OPTIONS]

Options:
      --config <DIR>
          The config: shell.slint and what it imports [default: $XDG_CONFIG_HOME/atria, or ~/.config/atria]

      --stats
          Also print, on stdout: compile time, heap before and after, what was compiled, and what creating each window cost on the software renderer

      --deny-warnings
          Exit 1 on any warning, as on an error

      --format <FORMAT>
          How to print what the check finds: human with the source lines, short one line each, json one document on stdout.
          
          The json is {"version": 1, "diagnostics": [...], "stats": ...}. `version` changes when a key is renamed, removed or changes type. A diagnostic has `level` (error or warning), `code` and `url` (a lint's rule and its page in the guide; null for anything else), `message`, `spans` and `children`. A span has an absolute `file_name`, `byte_start`, `byte_end`, `line_start`, `column_start`, `line_end` and `column_end` (null for a whole file), `is_primary` (the primary span comes first) and `label`. A child has `level` (note or help) and `message`. `stats` is null without --stats; its fields follow `atria msg stats --json` and change without a version bump. Paths in human and short are relative to the config directory.

          Possible values:
          - human: The source lines, as a compiler shows them
          - short: One line each
          - json:  One document on stdout
          
          [default: human]

      --renderer <RENDERER>
          How the windows draw; with `gpu`, `check` skips the lints of what only the GPU renderer draws

          Possible values:
          - software: Slint's software renderer into `wl_shm` buffers
          - gpu:      FemtoVG over EGL, software where EGL fails
          
          [env: ATRIA_RENDERER]
          [default: software]

  -h, --help
          Print help (see a summary with '-h')

Exit codes:
  0  no problems
  1  the config has problems, printed on stderr; with --deny-warnings, warnings too
  2  wrong command line, or no --config while neither XDG_CONFIG_HOME nor HOME is set
```

### `atria report`

```text
Print the facts for a bug report as Markdown: versions, session, config check, the running shell's state and recent warnings. Review it before sharing

Usage: atria report [OPTIONS]

Options:
      --config <DIR>
          The config: shell.slint and what it imports [default: $XDG_CONFIG_HOME/atria, or ~/.config/atria]

      --renderer <RENDERER>
          How the windows draw; with `gpu`, `check` skips the lints of what only the GPU renderer draws

          Possible values:
          - software: Slint's software renderer into `wl_shm` buffers
          - gpu:      FemtoVG over EGL, software where EGL fails
          
          [env: ATRIA_RENDERER]
          [default: software]

  -h, --help
          Print help (see a summary with '-h')
```

### `atria docs`

```text
Write the generated reference pages (the `@atria` library, the command line, the lints) as Markdown, or the library's `.slint` files for an editor

Usage: atria docs [OPTIONS]

Options:
      --out <DIR>
          The directory to write the pages into, created when missing

      --library <DIR>
          The directory to write the library's `.slint` files into, `lib.slint` and `lists.slint` among them: an editor's `@atria` library path

      --examples <DIR>
          The examples directory (`examples` of a checkout, `share/atria/examples` of the package), for the pages' "Shown in" lines

  -h, --help
          Print help
```

### `atria completions`

```text
Print a completion script for a shell (static: subcommands and options, not handler names)

Usage: atria completions <SHELL>

Arguments:
  <SHELL>
          The shell to complete for
          
          [possible values: bash, fish, zsh]

Options:
  -h, --help
          Print help
```

## `pinentry-atria`

The separate pinentry program for gpg-agent ([the passphrase dialog how-to](../how-to/pinentry.md)).

```text
Usage: pinentry-atria [--fallback PROGRAM] [ARGUMENT...]

Asks the running atria shell for a passphrase, as gpg-agent's pinentry program: it speaks the
Assuan protocol on standard input and output. Without a shell that shows requests it runs the
fallback pinentry, or refuses every request as cancelled.

Options:
      --fallback PROGRAM  The pinentry to run when no shell shows requests
                          [env: ATRIA_PINENTRY_FALLBACK]
  -h, --help              Print this help
  -V, --version           Print the version

Every other argument, such as gpg-agent's `--display :0`, goes on to the fallback.

Exit codes:
  0  the conversation with gpg-agent ended
  1  gpg-agent's pipe failed, or the fallback pinentry couldn't be run, or an option was misused
```
