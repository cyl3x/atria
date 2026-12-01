# Architecture

atria is a shell framework: a runtime that loads a shell config written in Slint, and the services and the Slint library such configs build on. It runs as one process with three kinds of thread. The reasons behind the larger choices are the [decisions](decisions.md); this page says how the parts fit.

## Principles

- **Never crash, never freeze.** A shell that dies leaves the user without a way to interact with the system. A failing service degrades and the rest runs on; a broken config never takes the shell down.
- **Event-driven.** No polling where an event source exists. Idle is zero wakeups ([performance](performance.md)).
- **The source of truth stays at the source.** A service re-reads absolute values from the system on every change and publishes a snapshot; nobody keeps state by applying deltas ([ADR 0007](decisions/0007-state-snapshots.md)).
- **Work by use.** A service does its costly work only while a window shows something that needs it ([ADR 0014](decisions/0014-lifetime-by-reference-work-by-use.md)).
- **Fast first frame.** Surfaces render before the services have connected.
- **Nothing pretends to be general.** What is compositor-specific carries the compositor's name (`Sway`); what every compositor's IPC gives is one `Compositor` shape. System library types stay inside their service crate.

## Threads

```
 main thread (UI)                 services thread                  PipeWire thread
┌──────────────────────────┐     ┌───────────────────────────┐    ┌────────────────┐
│ calloop event loop       │     │ tokio current_thread      │    │ pipewire-rs    │
│ Wayland: sctk + EGL      │◄────│ one LocalSet: the actors  │◄──►│ main loop      │
│ Slint: the config        │wake │ IPC server                │    └────────────────┘
│ the bridge               │────►│ blocking pool, on demand  │
└──────────────────────────┘ acts└───────────────────────────┘
```

- **UI thread** (`atria`): Wayland (smithay-client-toolkit, EGL, FemtoVG), Slint with the loaded config, the framework and the bridge, on an event loop of the platform's own. It never blocks: no `block_on`, no synchronous D-Bus call, no file I/O beyond the config.
- **Services thread** (`services`): one tokio `current_thread` runtime with a `LocalSet`. Every actor runs there, and so does the IPC server. A single-threaded runtime starts no worker threads and costs nothing while idle. Blocking work goes to the runtime's blocking pool through `atria_core::spawn_blocking`, which counts it per service ([ADR 0037](decisions/0037-self-reported-numbers.md)).
- **PipeWire thread** (`pipewire`): the PipeWire objects cannot move between threads; the audio service talks to them through channels.
- **Helper processes:** work that loads foreign code, can hang, or holds a secret runs in a process of its own, started through `Process` and killed with its process group: `atria-lock-auth` asks PAM per conversation of a method, `pinentry-atria` is the program gpg-agent starts, the polkit service relays polkit's own helper, and the calculator evaluates in the shell's own binary in a `calculate` mode (`run_helper`). The helpers that hold a password are not dumpable and lock the pages of their secret buffers in memory ([ADR 0001](decisions/0001-one-process-three-threads.md), [ADR 0013](decisions/0013-killable-helper-processes.md), [ADR 0032](decisions/0032-secrets-wiped.md)).
- **The lock's watchdog needs both threads.** While the session is locking or locked, the UI thread pings the systemd watchdog only if a task on the services runtime counted a beat since the last ping, so a hung services thread, which unlocks through the lock service, gets the shell killed and restarted into the lock. Nothing is armed while unlocked.

Crossing threads:

- **Service to UI:** an actor publishes a snapshot (its state and the answers to the queries), and a task on the services thread tells the UI thread, through the event-loop proxy, that something changed. The UI thread reads the latest state and availability of each service when it handles the message, so a stall skips stale snapshots. An event follows the state that caused it.
- **UI to service:** actions and the joined demand go into the actor's mailbox. A window's demand is sent before its actions.
- **Messages are plain data** (`Clone + Send`, no library types), so a service never depends on the toolkit.

## Crates

The crates sit in four groups under `crates/`; the directory name drops the `atria-` prefix of the package name.

| Group | Crate | Owns |
|---|---|---|
| `runtime/` | `atria` | The runtime as a library (`Shell`, `ShellBuilder`) and the command line over it. Loads a config with slint-interpreter, implements the bridge, holds the registry of services. The only crate that depends on slint-interpreter. |
| `runtime/` | `atria-framework` | The config's windows on screen (`Surfaces`), the IPC server and the lock that keeps one instance per display, the settings file, the config watcher, model helpers, and the hand-written part of the `@atria` library (`ui/`). Independent of how a config is compiled. |
| `runtime/` | `atria-wayland` | The Slint platform on Wayland ([the platform](development/wayland-platform.md)). The only crate with `unsafe` (EGL). |
| `base/` | `atria-core` | The actor runtime, the definition of a service's surface, the error classes, the shared drivers (`Aligned`, `FileWatch`, `Process`, `spawn_blocking`), images, secrets and bounded text. |
| `base/` | `atria-macros` | The derives and `#[service]`, re-exported by core. |
| `base/` | `atria-dbus` | The bus connection, following names, the property mirror, error classification. |
| `base/` | `atria-ipc` | The IPC protocol, the stats shapes, the socket path and the blocking client. Free of Slint. |
| `base/` | `atria-lease` | Temporary overrides of a setting that restore only what they changed. |
| `base/` | `atria-pictures` | Pictures from files nobody vetted: regular files only, size caps, decoder limits. |
| `services/` | `atria-<service>` | One crate per service: its state, view, actions and actor, and its generated `ui/<name>.slint`. |
| `testing/` | the crates in `crates/testing/` | The test tools ([testing](testing.md)). Dev-dependencies only. |
| `examples/` | `custom-service`, `lock-shell`, `greeter`, the full shells `gnotria`, `cytria`, `noctria`, and `features/` | A shell with a service of its own, the lock test shell, and the example configs. |

**The rule:** a service crate depends on crates in `base/` and on `testing/` only as a dev-dependency. It never depends on Slint, the runtime, the platform or another service, so a user's own service crate depends on `atria-core` alone and the user's binary on that and on `atria`. The exceptions are the crate of a shared global (`atria-compositor`, which `atria-sway` and `atria-hyprland` implement, [ADR 0024](decisions/0024-compositor-backend-per-compositor.md)) and `atria-lock-pam`, which depends on `atria-lock` for the helper contract, since it is part of that service.

Dependency direction: `atria` → `atria-framework` → `atria-wayland` and `atria-core`; `atria` → the service crates → `atria-core`, and the ones that use a D-Bus name → `atria-dbus` → `atria-core`. See [ADR 0003](decisions/0003-crate-layout.md).

<!-- crates-diagram:begin (generated by tools/update-reference.sh) -->
```mermaid
%% crates: every workspace crate and its dependencies on the others (dev-dependencies left out)
flowchart TD
  subgraph crates_base["crates/base/"]
    atria_core["atria-core"]
    atria_dbus["atria-dbus"]
    atria_ipc["atria-ipc"]
    atria_lease["atria-lease"]
    atria_macros["atria-macros"]
    atria_pictures["atria-pictures"]
  end

  subgraph crates_runtime["crates/runtime/"]
    atria["atria"]
    atria_framework["atria-framework"]
    atria_wayland["atria-wayland"]
  end

  subgraph crates_services["crates/services/"]
    atria_appearance["atria-appearance"]
    atria_applications["atria-applications"]
    atria_audio["atria-audio"]
    atria_backlight["atria-backlight"]
    atria_bluetooth["atria-bluetooth"]
    atria_calculator["atria-calculator"]
    atria_clock["atria-clock"]
    atria_compositor["atria-compositor"]
    atria_greetd["atria-greetd"]
    atria_hyprland["atria-hyprland"]
    atria_icons["atria-icons"]
    atria_idle["atria-idle"]
    atria_lock["atria-lock"]
    atria_lock_pam["atria-lock-pam"]
    atria_media["atria-media"]
    atria_network["atria-network"]
    atria_niri["atria-niri"]
    atria_notifications["atria-notifications"]
    atria_pad["atria-pad"]
    atria_pinentry["atria-pinentry"]
    atria_polkit["atria-polkit"]
    atria_power["atria-power"]
    atria_protocols["atria-protocols"]
    atria_session["atria-session"]
    atria_shapes["atria-shapes"]
    atria_sources["atria-sources"]
    atria_strings["atria-strings"]
    atria_sway["atria-sway"]
    atria_system["atria-system"]
    atria_tray["atria-tray"]
  end

  subgraph crates_testing["crates/testing/"]
    atria_e2e["atria-e2e"]
    atria_e2e_runner["atria-e2e-runner"]
    atria_headless["atria-headless"]
    atria_headless_fakes["atria-headless-fakes"]
    atria_headless_input["atria-headless-input"]
    atria_test_support["atria-test-support"]
  end

  subgraph examples["examples/"]
    custom_service["custom-service"]
    lock_shell["lock-shell"]
  end

  atria --> atria_appearance & atria_applications & atria_audio & atria_backlight & atria_bluetooth & atria_calculator & atria_clock & atria_core & atria_framework & atria_greetd & atria_hyprland & atria_icons & atria_idle & atria_ipc & atria_lock & atria_lock_pam & atria_media & atria_network & atria_niri & atria_notifications & atria_pad & atria_pinentry & atria_polkit & atria_power & atria_protocols & atria_session & atria_shapes & atria_sources & atria_strings & atria_sway & atria_system & atria_tray & atria_wayland
  atria_appearance & atria_audio & atria_backlight & atria_bluetooth & atria_lock & atria_network & atria_pinentry & atria_polkit & atria_session & atria_sources --> atria_core & atria_dbus
  atria_applications & atria_media & atria_tray --> atria_core & atria_dbus & atria_pictures
  atria_calculator & atria_clock & atria_compositor & atria_dbus & atria_greetd & atria_ipc & atria_lease & atria_pad & atria_pictures & atria_protocols & atria_shapes & atria_strings & atria_system & atria_test_support --> atria_core
  atria_core --> atria_macros
  atria_e2e --> atria_headless & atria_headless_input & atria_ipc
  atria_e2e_runner --> atria_headless
  atria_framework --> atria_core & atria_ipc & atria_wayland
  atria_hyprland & atria_niri & atria_sway --> atria_compositor & atria_core
  atria_icons --> atria_core & atria_pictures
  atria_idle --> atria_core & atria_dbus & atria_protocols
  atria_lock_pam --> atria_core & atria_lock
  atria_notifications & atria_power --> atria_core & atria_dbus & atria_lease
  custom_service --> atria & atria_core
  lock_shell --> atria & atria_core & atria_e2e & atria_framework & atria_headless_input & atria_lock & atria_polkit
```
<!-- crates-diagram:end -->

## Configuration

A **config** is a directory of `.slint` files with `shell.slint` as its entry point, and an optional `settings.toml`. It imports the framework's library as `@atria`: the window types, the framework's globals and elements, `Lists`, and one file per service global (`@atria/audio.slint`, …) generated from the service's Rust types. [The library reference](guide/reference/library/) lists every name. The library has no style: a config owns its theme ([ADR 0018](decisions/0018-building-blocks-not-style.md)).

**The runtime** compiles the config with slint-interpreter, creates its windows on the Wayland platform, fills each window's service globals from the services' snapshots, and turns callbacks into actions ([ADR 0020](decisions/0020-runtime-loads-slint-configs.md)). The `atria` binary is a thin `main` over the library: `Shell::builder()` starts from the built-in services, `.service::<S>(config)` adds one, and `build()?.run()` shows the config.

- **The generated root.** slint-interpreter reaches only what the compiled main file exports. The runtime compiles a generated root that re-exports `shell.slint`, every global the config's other files export, the globals the runtime fills, and the service globals whose files the config imports. A service's file is parsed only when the config names it.
- **The library is embedded** in the binary and served to the compiler through its file loader.
- **Windows** are the components `shell.slint` exports. Each inherits a window type and places itself with properties (`namespace`, `layer`, `anchors`, `margins`, `exclusive-zone`, `keyboard-focus`, `per-output`, `starts-hidden`, …). Placement properties may be bound to anything and move a shown window when they change. A window's `init` runs last, after the shared values are linked.
- **Errors.** A config is type-checked against the library when it loads and reports file, line and column. On a reload the last working config keeps running. A config that fails at startup shows a minimal error window (namespace `atria-error`) with the diagnostics.
- **Reload.** `atria msg reload` recompiles and swaps the windows. With `--hot`, a change in the config directory or `settings.toml` does too. The services outlive the swap: what the new windows ask of them is there at once, and nothing of the old windows stays.
- **Settings.** The config declares the settings it reads in its own `Settings` global with defaults; `settings.toml` overrides them by table and key. The framework reads each value with its position, the runtime converts it to the property's type, and a wrong value keeps its default and is reported ([ADR 0021](decisions/0021-settings-toml-fills-globals.md)).
- **Services in use.** A service starts when a loaded window references its global ([the bridge](#the-bridge)).

## The bridge

The bridge connects the windows' globals to the services. Its vocabulary is the five verbs of [ADR 0015](decisions/0015-five-verbs-read-ask-call-place-handle.md), where [ADR 0043](decisions/0043-attempts-track-what-a-call-did.md) renames the second to **query**:

| Verb | In a config | What the service sees |
|---|---|---|
| **read** | a binding reads a property of a global | a read of that property (a rate-driven or watched field counts) |
| **query** | a binding calls a pure callback with arguments | a query; each argument set is asked once, however many windows call it |
| **call** | a handler calls a callback | an action in the actor's mailbox |
| **place** | a window contains a generated element | an activity with joined parameters |
| **handle** | a window declares a callback named `<global>-<event>` | the event is delivered to it |

A pure callback that the UI thread answers from its arguments alone is a **function** (`Clock.format`): it needs no actor and is never pending. A **query** is answered by the actor: the binding sees the answer type's default until the answer arrives, and runs again when it does. An **ask** is one argument set of a query in a window's demand (`needs.queries::<Q>()` in the code).

### Lifetime by reference

A service runs while a loaded window definition **references** its global: in a binding, a handler, an alias, a global reached through a config global's code, or a handler for one of its events. The runtime also runs a service it needs itself: the lock whenever the config has a `LockWindow` kind, and the compositor service that says which output has the focus. Each service follows a `Lifecycle` (stopped, running, stopping) on the UI thread, so a start during a stop waits for the stop; a service that restarts while its last run still holds its bus name or socket would find them taken.

References come from the interpreter's `referenced_globals()` per window definition and from a generated table from event names to globals. A global referenced only through an event handler must be exported, so the bridge can connect it. Shared services (one actor behind several globals) stop when none of their globals is referenced.

### Work by use, and counting windows

A running service does costly work only for a **counting window**: a shown window or a `Logic` window, and, while the session is locked, a lock window or a `Logic` window. What a counting window's bindings read, ask and place joins into the service's demand, which is sent when it changes. A hidden window counts nothing, and a window on an output the compositor has powered off is hidden. `Logic` windows hold what must outlive the bars and panels: servers, agents and watchers.

- **Reads.** The window keeps its own copy of each read-tracked property (rate-driven or watched); whether a binding depends on the copy says whether it is read. The copy is asked, never the common property, which has the readers of every window.
- **Queries and probes.** A pure callback a binding calls gets a probe property in the window for that argument set, so the call reads it; the binding runs again when the answer changes. A probe nothing depends on is dropped when the window settles.
- **Holds.** A call to a hidden window, and an action, keep their window counting until the service has delivered or gone quiet ([ADR 0041](decisions/0041-a-call-or-an-action-counts-its-window.md)).
- **Activities.** A generated element has `property <bool> active: G.<activity>(params…); changed active => {}`, an answered-query probe. The empty `changed` handler makes the call happen. Two placed elements join per parameter by min, max, union or any. Servers and agents are placed in `Logic` windows only (lint `activity-outside-logic`), because an `if` in a hidden layer window does not update while hidden.
- **Settling.** A window settles after each frame it draws and before each action it sends, and a `Logic` window, which never draws, after each command (a keybinding, `atria msg`, a service's update) and after each frame of another window, so an `if` toggled by a command takes effect at once. A settle that finds nothing changed copies nothing, and a `for` that asks per row costs the same per row as one ask.
- **Visibility.** `atria msg why <Global>` says why a service runs, and what each counting window reads, asks and places of it. The [lints](guide/reference/lints.md) catch the mistakes the compiler cannot.

### The reload freeze

A reload would stop and restart a service whose windows are swapped. The runtime holds the joined demand as the services last heard it from before the swap until a thaw that is queued after the new windows' first frames, then sends what changed. A service the new windows use as the old ones did hears nothing (no bus-name churn). A service no new window references stops once the windows are swapped.

### Publishing

A snapshot is shown through each global's view, with the global's contexts, into one **common property** per property of the global; every window's copy is linked to it (`Property::link_two_way`) when the window is created. An update costs the same for one window as for thirteen, and every window, hidden or not, shows the current state, so a hidden window has nothing to catch up on when it is shown. What each window asks for is not linked (the demand is per window), nor are the per-window globals `Surface`, `Screen`, `Placement` and `Settings`.

Answers to queries wake the bindings whose answer changed, and so do changes of the attempts they read (see below). A function over the service's state also runs again at every new state. Lists are kept as long-lived models changed in place, so a `for` over a list keeps the components of the rows that remain.

### Actions and events

An action goes to the actor's mailbox, after the window's demand: the one ordered mailbox flushes pending demand before each action. An action marked `activates` first collects an xdg-activation token on the UI thread. An action is a setter or a command ([how each waits](development/services.md#actions)). A call whose action has an **attempt** is begun in the service's table of attempts on the UI thread, so every window reads `busy` in the next frame; the services thread ends it, and wakes the UI only for an attempt a window watches ([decision 0043](decisions/0043-attempts-track-what-a-call-did.md)).

An event is a typed window callback: `atria check` verifies its name and signature, and each global's event prefix is reserved. The runtime calls the handler in the window on the output with the focus, or, for a reply event, in the window that last called an action of the global; while the session is locked, input events reach only lock windows.

## Services

A service is an actor ([ADR 0008](decisions/0008-actor-service-model.md), [ADR 0010](decisions/0010-work-for-reconciliation.md)): a value made from its config, typed action handlers, and the work it does now, declared as a pure function of demand and state. The author's guide is [development/services.md](development/services.md); this is the model.

- **Declaration.** `impl Service for S { surface, start, work, retry_when }` declares the service; `surface` registers the globals and the action handlers. A service not yet moved over uses `#[service(state = …, view = …, …)]` on an inherent `impl S { start, work_for, … }` block, which expands to the same. The service's surface, one global with its properties, actions, queries, functions, activities and events, is typed Rust with derives, and `ui/<name>.slint` is generated from it ([ADR 0009](decisions/0009-typed-service-surface.md)).
- **Handlers run one at a time** on the services thread's `LocalSet`, so nothing an actor holds has to be `Send`. A slow call goes out on a task of its own (`Ctx::spawn_in`) and its result comes back as a handler; calls for one target run in order and a newer one replaces one that waits. A slow peer never holds the actor up.
- **`work(&needs)`** (`work_for(&demand)` in the `#[service]` form) returns keyed work items (events, timers, held resources, processes). The runtime reconciles them by kind, name and key after every handler and need change, and again until the work settles (at most eight rounds): a new item starts, a gone one stops, a kept one takes its new parameters in place. `work` reads no clock; a deadline comes from a field.
- **Publishing** moves the new state into the snapshot; an equal state wakes nobody. Answers are kept per ask and dropped when the ask leaves.
- **Failure.** Every service error classifies its recovery, and a panic is `Retry` ([ADR 0002](decisions/0002-panic-unwind-and-recovery-classes.md); the classes are in [errors and recovery](development/services.md#errors-and-recovery)). The service's availability and its reason reach the config as `available` and `availability` ([`ServiceAvailability`](guide/reference/library/ServiceAvailability.md)).
- **Cost accounting.** The runtime counts, per service and always, the polls and time of its handlers and work, the blocking jobs and their CPU, and the UI thread's time applying its updates (`atria msg stats`).

### Script services

A config's own global filled by a program (a script global) follows the same rules: the program runs while a counting window reads or asks the global, and a reload that leaves the script unchanged does not restart it.

## The Wayland backend

atria runs Slint on its own Wayland layer-shell backend ([ADR 0023](decisions/0023-own-layer-shell-backend.md)); [the platform page](development/wayland-platform.md) has the details.

- Every window is a layer surface, an `xdg_toplevel` (`NormalWindow`), or, while the session is locked, a lock surface; a popup is an `xdg_popup` of the surface it opens from.
- Rendering uses one EGL context shared by all windows with FemtoVG, or Slint's software renderer into `wl_shm` buffers; it is driven by frame callbacks, so a hidden surface or a screen that is off draws nothing and runs no animation.
- The platform owns the Wayland connection. It does not know what a window shows or when: the framework decides that. Compositor state (windows, workspaces) comes from the compositor's service.
- A second Wayland connection belongs to the `protocols` service, on the services thread and opened only while a window uses one of its globals (`Toplevels`, `Workspaces`, `Idle`, `Outputs`, `Gamma`, `Capture`, `Clipboard`, `InputMethod`) ([ADR 0025](decisions/0025-portable-protocol-globals.md)).

### Compositors

One `Compositor` global has a backend per compositor over its own IPC client (`sway`, `hyprland`); what is compositor-specific keeps the compositor's name, and a config that imports `Sway` or `Hyprland` is specific to that compositor ([ADR 0024](decisions/0024-compositor-backend-per-compositor.md)). The platform itself needs `wlr-layer-shell` and the other protocols [the platform page](development/wayland-platform.md#compositor-requirements) lists.

## Shared state

The properties of a `State` global the config exports are the same in every window and keep their values across reloads, matched by name while their type fits. A `Saved` global's also survive restarts, in `$XDG_STATE_HOME/atria/saved.json`, written one second after a change and at exit. They hold state a config sets from code, not bindings. Each property has one common property, and every window's copy is linked to it before the window's `init`, so an `init` that writes one overwrites the kept value at every reload ([ADR 0017](decisions/0017-linked-globals-and-shared-state.md)).

## IPC

- **Socket:** `$XDG_RUNTIME_DIR/atria/<WAYLAND_DISPLAY>/ipc.sock`. The display in the path keeps a test session from colliding with the live shell. An unset display is `wayland-0`; bytes other than letters, digits, `-` and `_` are percent-encoded.
- **One instance per display:** the instance holds an `flock` on `ipc.lock` next to the socket, a file with its process id. A second instance fails at startup naming that process id. With the lock held, a socket left by a crashed instance is replaced. On shutdown the instance removes both files, then releases the lock.
- **Server:** a task on the services runtime. It hands each request to the UI thread over a channel with a way back for the response. A connection's requests are answered one at a time, in order.
- **Protocol:** JSON lines. A client writes one request per line and reads one response line for each; a line that is not a request, or is longer than 64 KiB, gets an error and the connection stays open.

  ```
  → {"command":"toggle","namespace":"switcher"}
  ← {"status":"ok"}
  → {"command":"call","name":"volume","args":["up","5"]}
  ← {"status":"ok","value":"42"}
  → {"command":"call","name":"pick","wait":true}
  ← {"status":"pending"}
  ← {"status":"ok","value":"Monitor: DP-1"}
  → {"command":"call","name":"volum"}
  ← {"status":"error","code":"unknown-handler","message":"the config has no IPC handler `volum`","hints":["did you mean `volume`?","`atria msg list` shows what the shell offers"]}
  ```

  The requests, their fields and the error codes are in the [IPC reference](guide/reference/ipc.md). The wire format is public interface.
- **Handlers are window callbacks** ([ADR 0028](decisions/0028-ipc-handlers-are-window-callbacks.md)). A config declares public callbacks on its windows, and `atria msg call NAME [ARG…]` invokes them; arguments are text, converted to the callback's parameter types. A handler of a `per-output` kind runs in its window on the focused output; sway bindings reach handlers as `bindsym … nop atria call NAME`.
- **Deferred answers.** A handler that cannot answer at once calls `Ipc.defer()`, keeps the id it returns, and answers with `Ipc.reply(id, value)` or `Ipc.fail(id, message)` from any later event. A call with `wait` hears `pending` first and then the final answer on the same connection, without a time limit of the shell's. The deferral ends with an answer, with the client closing its end, or when the window whose handler deferred it goes (a reload, an output that disappears). Only a call from the socket can wait: a sway binding `nop atria call NAME` has nobody to answer, so `defer()` returns 0 there.
- **The screen-share chooser:** `msg call` with `wait` serves xdg-desktop-portal-wlr's chooser ([how-to](guide/how-to/screen-share-chooser.md), [ADR 0028](decisions/0028-ipc-handlers-are-window-callbacks.md)).
- **The CLI** is the same binary: `atria msg` talks to the instance on `$WAYLAND_DISPLAY` without starting Wayland, Slint or the services thread. Exit codes: 0 done; 1 the shell refused; 2 a wrong command line; 3 no shell reachable, no answer within 5 s, or no deferred answer within `--timeout`.
- **Test mode.** A shell started with `ATRIA_TEST_MODE=1` also answers the test requests ([testing](testing.md#test-mode)); without the variable they are refused.

## Startup and shutdown

Startup, in this order:

1. Read `settings.toml`, falling back to defaults.
2. Connect to Wayland, set up EGL, compile the config's first-frame windows, render them with placeholder state, and log the milestone with its time since process start.
3. Start the services thread. Services start as the config references them and fill in the placeholders.
4. After the first frame, compile the rest of the config (the windows that start hidden) and create them hidden. If that half does not compile, the windows already shown go and the errors are shown instead: the config is one config.

The two-step compile applies when `shell.slint` only re-exports its windows from other files and each window to defer sets `starts-hidden: true` in its own component, binds `shown-while` or inherits `Logic` (a lock window is never deferred); a command or request that arrives before the second half is compiled compiles it first. A reload compiles everything at once. After the compile the heap is trimmed ([ADR 0022](decisions/0022-compile-pipeline.md)).

Shutdown and failure:

- SIGTERM and SIGINT end the event loop; the services get a bounded time to stop (2 s for the actors, a few more seconds for blocking jobs); the process exits. `atria msg quit` does the same and is refused while the session is locked; a signal that ends the shell while locked makes it exit with a failure status, so a supervisor restarts it into the lock.
- Losing the Wayland connection means the compositor is gone: exit.
- A panic on the UI thread ends the process with a non-zero status, and the systemd user service restarts it.
- State that must survive a restart, such as do-not-disturb, is written under `$XDG_STATE_HOME/atria/`. The notification history lives in memory and starts empty.
