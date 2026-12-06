# Troubleshooting

Start with the log and `atria check`; most problems show up in one of them.

```sh
journalctl --user -u atria -f     # the running service
atria check                       # the config, without running it
atria msg stats                   # what the running shell is doing
atria msg why Audio               # why a service runs, and what asks it for work
atria msg tree                    # what every window lays out
```

- [A config that will not load](#a-config-that-will-not-load)
- [A window that does not appear](#a-window-that-does-not-appear)
- [An element in the wrong place](#an-element-in-the-wrong-place)
- [A value that stays empty](#a-value-that-stays-empty)
- [A service shown as unavailable](#a-service-shown-as-unavailable)
- [A high idle cost](#a-high-idle-cost)
- [Animations that stutter](#animations-that-stutter)
- [`atria msg` cannot reach the shell](#atria-msg-cannot-reach-the-shell)
- [Reporting a bug](#reporting-a-bug)

## A config that will not load

What you see depends on when it broke:

- **At startup,** an error window along the top of the screen lists the errors, and the shell reloads as soon as a fix is saved (with `--hot`; otherwise run `atria msg reload`).
- **On a reload,** nothing changes on screen: the previous version keeps running, and the log says `config error` for each problem and `the config doesn't compile: the previous version keeps running`. `atria msg reload` prints the first error and exits 1.

Run `atria check` to see them all, with file, line and column. It also compiles every component the config's files export that no window uses, which takes about a tenth of a second more on a large config. Common ones:

| Message | Cause |
|---|---|
| `No exported type called 'Audi' found in "@atria/audio.slint"` | a misspelt import: look the name up in the [library reference](reference/library/README.md) |
| `Cannot access id 'Audio'` | a global used but not imported |
| `Unknown property colour in LayerWindow` | a property that does not exist on that element (the reference page of the window or component lists them) |
| `... is part of a binding loop (root.a -> root.b -> root.a)` | two bindings read each other ([lists and memory](performance/lists-and-memory.md#binding-loops)) |
| `Cannot access id`, `A global component cannot have animations`, `The property is not changed as part of this transition`, `Cannot convert string to AccessibleRole` | a Slint rule of a shell's config: [Slint traps in a shell](slint-for-shells.md#slint-traps-in-a-shell) |
| `` `Settings` has no property `colour` `` | a plain key in `settings.toml` that `Settings` does not declare |
| `` `theme.colour` names no property of `Theme` `` | a field of a table that the global it fills does not declare |
| `` `count` expects a whole number `` | a value of the wrong type ([settings reference](reference/settings.md)) |
| `` `shell.slint` is missing `` | `--config` points at a directory without `shell.slint` |

A bad `settings.toml` does not stop the shell: the running shell logs the problem and keeps the default for that key, or the last good file on a reload. `atria check` reports the same problems as errors so a build fails early.

If the config compiles but behaves wrongly, look at what the [lints](lints.md) say first: `atria check` prints them as warnings. Then:

- **A filter that finds nothing:** `Lists` conditions name fields as text (`Lists.equals("urgency", "critical")`), and a field the row does not have never matches ([`list-field-unknown`](lints.md#list-field-unknown)).
- **A handler that never runs:** an event is a callback named `<global>-<event>` of a window; a misspelt name or other argument types are [`event-unknown`](lints.md#event-unknown) and [`event-signature`](lints.md#event-signature). A hidden window's `shown()` and `hidden()` are events too, and `atria msg call` does not list them.
- **A script global that stays empty:** the log has one warning per skipped key or wrong value, and `atria check` reports a malformed `script` ([script services](script-services.md)). The program runs while a counting window reads or queries the global, and for a call.

## A window that does not appear

Check, in this order:

1. **Is it exported?** `export component Bar inherits LayerWindow`. `atria msg list` shows the handlers and the windows that start hidden that the shell found.
2. **Does it start hidden?** A window with `starts-hidden: true` stays hidden until `atria msg show NAMESPACE`, `Shell.show("NAMESPACE")` or its `shown-while` shows it. `msg stats` shows each window's state.
3. **Does it have a size?** A window is as large as its content: put the content in a layout. A `width` on an element outside a layout does not size the window.
4. **Is the namespace unique?** `show`, `hide` and `toggle` find windows by it.
5. **Is it behind something?** The `layer` decides: `top` is above windows but below fullscreen ones (`overlay` is above those).
6. **Does `msg stats` list it at all?** If not, the config did not load the version you think it did: check the log.
7. **Is its output powered off?** The runtime hides a window on an output that is off, and `wlopm` can't switch outputs while the shell runs. Use the compositor's own command, such as `swaymsg output '*' power off` or Hyprland's `dpms` dispatcher.

## An element in the wrong place

`atria msg tree [NAMESPACE]` prints the elements of a shown window, each with its type, `#id`, layout kind, `x,y` and `width×height` in logical pixels from the window's top left corner (`--json` for a tool). A hidden window is listed without elements.

```
$ atria msg tree bar
bar
  LayerWindow #root  0,0 300×40
    HorizontalLayout #row  0,0 300×40
      Rectangle #clock  6,6 40×28
      Rectangle  56,6 50×28
```

A layout's `padding`, `spacing` and `alignment` are not in the tree; read them from the children. Here the first child is 6 from the row's edge (the padding) and the second starts 10 after the first ends (the spacing, from `56 - (6 + 40)`). Free space at an end of the row is the alignment, but fixed-size children leave the same space with the default `stretch` as with `start`, so the tree can't tell those two apart. An element with opacity under 1, or one that a parent clips away (`visible: false`, a hidden parent), says so on its line (`opacity 0.5`, `hidden`); an element outside the window's bounds is not marked. It works without test mode. Typed text, text content and values are left out, but accessible labels are shown and can carry data such as a notification's summary or a window's title: read the dump before you share it.

An element that sits somewhere unexpected without an error is usually one of two traps: [where an element goes](slint-for-shells.md#where-an-element-goes) and [`parent` is lexical](slint-for-shells.md#parent-is-lexical).

## A value that stays empty

A service works for what a counting window reads, queries and places ([counting windows](concepts.md#counting-windows)). `atria msg why <Global>` prints which windows reference the global and what each counting window reads, queries and places of it:

- **The global is not referenced:** a service nothing references never starts, and `msg stats` does not list it ([concepts](concepts.md#lifetime-by-reference-work-by-use)).
- **Only a hidden window reads it:** a hidden window does not count. Read it in a shown window, or in a `Logic` window.
- **A property needs an element placed:** `Network.secret-request` is filled only while `NetworkSecretAgent {}` exists in a `Logic` window ([`activity-missing`](lints.md#activity-missing)). A server or an agent placed in a layer window stops when that window hides ([`activity-outside-logic`](lints.md#activity-outside-logic)).
- **A query is pending,** or made in a handler ([`query-in-handler`](lints.md#query-in-handler)).
- **A flag was not read:** `Audio.sink` means something only while `Audio.has-sink`, `Power.summary` only while `Power.has-summary`.

## A service shown as unavailable

A service that cannot reach its backend sets `available` to false, empties its lists and sets `availability` to the reason. `msg stats` shows the same in the state column of **Services**, and `atria msg status` shows one line per service with how long it has been in that state, how often it failed, what it waits for and the last error. The shell never stops because of it: the service retries with backoff and the values come back by themselves.

The values and what each means are on the [`ServiceAvailability`](reference/library/ServiceAvailability.md) page; `msg stats` says `not supported` for `not-supported`. What to try:

| `availability` | What to try |
|---|---|
| `starting` | Wait a second: normal after the shell starts. A protocol global (`Capture`, `Outputs`, …) says it until the compositor's globals have been read. If it stays, read the service's lines in the log. |
| `restarting` | Look at the daemon: it crashed or was restarted. The service recovers when the daemon is back. |
| `not-running` | Start the daemon or socket, for example `systemctl --user status pipewire` or `systemctl status upower` (PipeWire for `Audio`, UPower or a power profiles daemon for `Power`, NetworkManager for `Network`, BlueZ for `Bluetooth`, the compositor's IPC socket for `Sway` and `Compositor`). On a machine without it (no battery daemon on a desktop, no Bluetooth) the reason is permanent; hide the widget with `if X.available`. |
| `no-permission` | Read the log line of the service. Game controllers need the seat's access: `programs.atria.pad.enable` in the NixOS module, or the udev rule of [the optional parts](install-other-distributions.md#6-optional-parts). |
| `in-use` | Stop the other program that holds it, such as another polkit agent. |
| `not-configured` | `Lock`: the PAM service `atria-lock` is not installed, so the session is never locked (the log has an `error` line); on NixOS set `programs.atria.enable = true`, elsewhere install the PAM file ([the lock](install-other-distributions.md#4-the-lock)); `atria-lock-auth` must be in the directory of the `atria` binary. `Compositor`: the shell has no Wayland display to connect to (an IPC compositor's variable naming a live instance picks that compositor's backend, else the protocols serve it; it is `not-supported` where the compositor has neither window protocol). |
| `not-supported` | The compositor lacks the Wayland protocol the global needs: use one that has it, or the compositor's own global (`Sway`). |

## A high idle cost

An idle shell uses no CPU and wakes the machine no times. [Find what costs](how-to/find-what-costs.md) goes from what you see to the meter and the rule that fixes it.

## Animations that stutter

[Frames and animations](performance/frames.md) has the rules and when `--renderer gpu` pays.

## `atria msg` cannot reach the shell

`atria msg ...` exits 3 when no shell answers. The socket is named after the Wayland display, `$XDG_RUNTIME_DIR/atria/$WAYLAND_DISPLAY/ipc.sock`, so the command must run in an environment that has the same `WAYLAND_DISPLAY` as the shell (a terminal inside the session does; a service started elsewhere may not). A second shell on the same display refuses to start and names the process that holds it.

Exit code 1 means the shell answered and refused: an unknown handler name (the message suggests close names), wrong arguments, or a handler that failed. `atria msg list` shows what the shell offers.

## Reporting a bug

`atria report` prints what a maintainer asks for first as Markdown: the versions of atria, the running shell, Slint, the kernel and the distribution; the compositor and the session's variables; what `atria check` says about the config; and, when a shell runs, `msg status`, `msg stats` and the last warnings and errors it logged. Without a running shell it says so and prints the rest.

```sh
atria report > report.md
```

Your home directory is written as `~`, and no host or user name is added. Read the output before you share it: window titles, service errors and file names can still say more than you want to.
