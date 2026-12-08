# Architecture decisions

Each record states a decision, the context it answers, what it costs and rules out, and the alternatives weighed. A record that amends or supersedes another says so in its status. How the parts fit together is in the [architecture](architecture.md).

## Runtime and process

| No. | Decision | In short |
|---|---|---|
| 0001 | [UI on the main thread, services on one runtime, PipeWire on its own thread, one process](decisions/0001-one-process-three-threads.md) | The UI, the services and PipeWire are threads of one process. |
| 0002 | [`panic = "unwind"`, `thiserror` enums, and an error that classifies its recovery](decisions/0002-panic-unwind-and-recovery-classes.md) | Failures are caught and classified, never fatal to the shell. |
| 0003 | [One crate per service, the framework and the library in one crate, the Wayland platform on its own](decisions/0003-crate-layout.md) | What a crate owns, and where `unsafe` may appear. |
| 0007 | [Service state is published as snapshots re-read from the source, never derived from deltas](decisions/0007-state-snapshots.md) | A service publishes whole states read from the source. |
| 0014 | [A service runs while a window references its global, its work runs while a counting window uses it](decisions/0014-lifetime-by-reference-work-by-use.md) | When a service exists and when it works (amended by 0041). |
| 0041 | [A call or an action counts its window until it is done](decisions/0041-a-call-or-an-action-counts-its-window.md) | A call or an action holds its window's demand. |
| 0037 | [Profiling uses external tools; the shell reports its own numbers only when asked](decisions/0037-self-reported-numbers.md) | Counters that cost nothing until asked. |
| 0038 | [A hidden window gives its GPU memory back, and the heap is trimmed after windows go](decisions/0038-hidden-window-releases-gpu.md) | Renderer memory is released on hide. |

## Services

| No. | Decision | In short |
|---|---|---|
| 0008 | [A service is a supervised actor declared with `#[service]`; processes go through one driver; extensions are crates and config sources](decisions/0008-actor-service-model.md) | The shape of a service, its supervision and how it is extended (amended by 0045). |
| 0045 | [A service declares its surface on the `Service` trait, and the trait's bounds refuse a wrong handler](decisions/0045-service-trait-surface.md) | `Service::surface` replaces `#[service]`. |
| 0009 | [A global's surface is typed Rust, mapped to Slint by generated tables](decisions/0009-typed-service-surface.md) | Derives declare a global once; Slint files are generated. |
| 0010 | [A service declares its work as keyed items, reconciled to a fixed point](decisions/0010-work-for-reconciliation.md) | Timers, watchers and agents are declared as a function of demand. |
| 0011 | [Every D-Bus client shares one property mirror; test fakes are our own](decisions/0011-shared-dbus-mirror.md) | One cache of D-Bus properties serves every client. |
| 0012 | [A lease is a temporary override that restores only what it changed and survives a restart](decisions/0012-leases.md) | Temporary overrides that never overwrite someone else's change. |
| 0013 | [Work that can hang or leak runs in a helper process the service can kill, only while used](decisions/0013-killable-helper-processes.md) | Unbounded evaluation runs in a process that can be killed. |
| 0024 | [One `Compositor` global with a backend per compositor; what is specific keeps the compositor's name](decisions/0024-compositor-backend-per-compositor.md) | One shape for windows and workspaces on every compositor (amended by 0046). |
| 0025 | [The portable Wayland protocol globals are one service on a connection of their own, bound only while used](decisions/0025-portable-protocol-globals.md) | Eight globals behind one connection, bound only while used (amended by 0046). |
| 0046 | [The protocols service backs `Compositor` where no IPC compositor answers](decisions/0046-protocols-back-compositor.md) | The fourth `Compositor` backend; `Toplevels` and `Workspaces` go. |
| 0048 | [The drawing is a service that holds the document and answers tiles](decisions/0048-sketch-document-in-a-service.md) | One document across windows, rastered into a tiles query, paced by presentation (amended by 0050). |
| 0049 | [Capture keeps stills by name, taken one at a time in numbered captures](decisions/0049-capture-keeps-stills-by-name.md) | Named stills, one picture each, bounded by what windows ask for; the live sample has a slot of its own (amends 0026). |
| 0050 | [Sketch canvases are names](decisions/0050-sketch-canvases-are-names.md) | Any number of canvases, tiles by canvas, per-canvas damage, `discard` (amends 0048). |
| 0026 | [Capture is one job at a time in shared memory, scaled and encoded off the runtime; the screenshot tool is a config](decisions/0026-capture-one-job.md) | How frames are taken, scaled and kept. |

## The config model

| No. | Decision | In short |
|---|---|---|
| 0015 | [A config talks to services through five verbs: read, ask, call, place, handle](decisions/0015-five-verbs-read-ask-call-place-handle.md) | The whole vocabulary between a config and a service (amended by 0043). |
| 0043 | [An attempt tracks how the latest call of an action on its target went](decisions/0043-attempts-track-what-a-call-did.md) | A call's progress and failure; "ask" is "query". |
| 0016 | [An activity is a generated element whose `active` probe counts as use; servers and agents live in `Logic` windows](decisions/0016-activities-in-logic-windows.md) | Elements that act while placed; where servers and agents go. |
| 0017 | [A service global and the `State` and `Saved` globals are one value linked into every window](decisions/0017-linked-globals-and-shared-state.md) | One value per property, shared by every window. |
| 0018 | [The library offers building blocks that carry behaviour, not a style; script services stand in for Rust](decisions/0018-building-blocks-not-style.md) | The library carries behaviour; looks and small services are the config's. |
| 0020 | [atria is a runtime that loads Slint configs; a user's shell and the greeter are configs](decisions/0020-runtime-loads-slint-configs.md) | A shell is a Slint config loaded by the runtime. |
| 0021 | [A config's windows are the components `shell.slint` exports; `settings.toml` fills the config's globals](decisions/0021-settings-toml-fills-globals.md) | How windows are named and how `settings.toml` reaches them. |
| 0022 | [Configs compile at edition 1.19 with a vendored interpreter; the first load splits the compile, and the heap is trimmed afterwards](decisions/0022-compile-pipeline.md) | Edition, interpreter, split startup and heap release. |
| 0028 | [IPC handlers are public callbacks of the config's windows; an answer may be deferred; `msg call` is the portal's chooser](decisions/0028-ipc-handlers-are-window-callbacks.md) | How a running shell is called, and how a call is answered later. |
| 0040 | [The runtime owns one key of settings.toml, `atria`](decisions/0040-one-runtime-key-in-settings.md) | Everything the runtime reads lives under `atria`; a config loses no other name. |

## Windows and Wayland

| No. | Decision | In short |
|---|---|---|
| 0019 | [The runtime owns a window's lifecycle, so configs animate and show windows without timers](decisions/0019-window-lifecycle-by-runtime.md) | Show, hide, linger and Escape without timers in the config. |
| 0023 | [Slint runs on atria's own Wayland layer-shell backend](decisions/0023-own-layer-shell-backend.md) | The Wayland platform Slint renders on (amended by 0044). |
| 0044 | [Windows draw with the software renderer unless `ATRIA_RENDERER=gpu`](decisions/0044-software-renderer-by-default.md) | The default renderer, and when the GPU one pays. |
| 0027 | [Keys go only to the shell's own windows; on-screen keyboards and the pad type through Wayland's virtual devices, only where the user allows it](decisions/0027-virtual-input-and-key-routing.md) | Who may type where, and how an on-screen keyboard shows itself. |
| 0042 | [A window takes a drop and starts a drag through `wl_data_device`, and the content is read and written on the loop](decisions/0042-drops-into-windows.md) | Which drags a window takes and starts, and how their content moves. |

## Security and login

| No. | Decision | In short |
|---|---|---|
| 0029 | [Only PAM unlocks the session; a lock is made only when it can be unlocked](decisions/0029-lock-unlocks-only-by-pam.md) | The lock's rules, its restart behaviour and what apps see. |
| 0030 | [Unlocking offers several methods, one PAM service and one helper process each, in parallel](decisions/0030-authentication-methods.md) | Parallel methods, passive and typed, and how they end. |
| 0031 | [The Polkit agent and pinentry relay the system's own helpers; a request nobody shows is cancelled](decisions/0031-credential-agents.md) | Agents relay the system's helpers and hold no authority. |
| 0032 | [Secrets are wiped where atria holds them, and the pinentry and lock helpers are not dumpable](decisions/0032-secrets-wiped.md) | Where secrets are wiped and which processes are not dumpable. |
| 0033 | [What a config sees from outside is bounded and cleaned where it enters; sandboxed senders get fewer privileges](decisions/0033-outside-input-bounded.md) | Limits and cleaning for text, bodies, output and paths. |
| 0034 | [A greeter is a config under greetd; the runtime quits once greetd accepts a session](decisions/0034-greeter-under-greetd.md) | Login through greetd and what the greeter remembers. |

## Testing

| No. | Decision | In short |
|---|---|---|
| 0035 | [A headless session runs sway with private buses, directories and virtual input, so tests never touch the user's system](decisions/0035-headless-session.md) | Private buses, directories and input for tests and measurements. |
| 0036 | [End-to-end tests see through Slint over IPC and act through the compositor](decisions/0036-e2e-through-slint-and-compositor.md) | How tests find elements and how they act. |

## Build and project

| No. | Decision | In short |
|---|---|---|
| 0004 | [The project is GPL-3.0-or-later](decisions/0004-gpl-3-or-later.md) | The licence. |
| 0005 | [Patched dependencies are vendored as a per-crate patch series, written so they could go upstream](decisions/0005-vendored-patch-series.md) | How changes to Slint and femtovg are carried. |
| 0006 | [1.0 promises the config-facing interfaces; the Rust crates stay unstable](decisions/0006-public-interface-promise.md) | What 1.0 promises and what stays unstable. |
| 0039 | [The Nix modules follow nixpkgs' and home-manager's shape; builds use crane; tools come from nixos-unstable, Rust from `rust-toolchain.toml`](decisions/0039-nix-modules-and-builds.md) | Module shape, build tool and toolchain (amended by 0047). |
| 0047 | [atria is built once on the baseline release, relinked to the system's libraries and served from a binary cache](decisions/0047-baseline-build-relinked.md) | One cached build for every nixpkgs from the baseline on. |
