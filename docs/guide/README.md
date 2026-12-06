# The atria guide

For people writing a shell with atria: a config of Slint files that the runtime loads and backs with services (compositor, audio, power, network, notifications, ...). No Rust or atria knowledge is needed, and a little Slint is enough ([Slint for shells](slint-for-shells.md) has the rest). Contributors to atria itself start at [docs/README.md](../README.md).

The copy installed with the package (`share/doc/atria/guide`) holds this guide and its reference only; a link that leaves it resolves in a checkout of the repository.

## Learn

Start here, in this order:

1. **[Getting started](getting-started.md).** Write a first bar, start it, reload on save, break it and run `atria check`, then add the volume and a click. About fifteen minutes, from an installed atria ([install and start atria](how-to/install.md)).
2. **[Tutorial](tutorial/README.md).** Grow that bar in four steps on your own file: workspaces and the clock, volume and battery, a panel that opens from the bar and from a key, a theme from `settings.toml`. Each step has a config that passes `atria check --deny-warnings` to compare with.

## Do

Pick the job:

- **[How-to pages](how-to/README.md).** One page per job, the shortest correct form: a bar per output, a window that fades, an OSD, a dialog, a dropdown, a key binding, a list from a service, a dock. Each with a checked snippet and its traps. Every [`examples/features/<name>/`](../../examples/features/) config is a runnable how-to for its feature.
- **[Troubleshooting](troubleshooting.md).** A config that will not load, a window that does not appear, a value that stays empty, a service shown as unavailable, a high idle cost.
- **[Migration](../../MIGRATION.md).** What each release breaks, and the edit to make.
- **[Install and start atria](how-to/install.md)**, and on other systems [Arch Linux and Ubuntu](install-other-distributions.md).
- **[Previewing a config](previewing.md).** The private headless session: look at a config, a greeter included, without touching your desktop.
- **[Editor setup](editor-setup.md).** Completion, diagnostics and hover for `.slint` files and `@atria`.

## Understand

Read these once, then come back when something surprises you:

- **[Slint for shells](slint-for-shells.md).** The parts of Slint a shell uses.
- **[Concepts](concepts.md).** The five verbs (read, query, call, place, handle), the words of the guide, counting windows, lifetime by reference and work by use, `Logic` windows, `State`, `Saved` and `Settings`, script globals, availability, styling.
- **[Performance](performance.md).** What wakes the shell, what a frame costs, and the rules by topic: [frames and animations](performance/frames.md), [commands and scripts](performance/commands-and-scripts.md), [services and demand](performance/services.md), [lists and memory](performance/lists-and-memory.md). [Find what costs](how-to/find-what-costs.md) goes by symptom.
- **The system around the shell:** [the architecture](../architecture.md) and the [decisions](../decisions.md); the ones that shape a config are [lifetime and work](../decisions/0014-lifetime-by-reference-work-by-use.md), [the five verbs](../decisions/0015-five-verbs-read-ask-call-place-handle.md), [activities in `Logic` windows](../decisions/0016-activities-in-logic-windows.md), [linked globals](../decisions/0017-linked-globals-and-shared-state.md), [the window lifecycle](../decisions/0019-window-lifecycle-by-runtime.md) and [`settings.toml`](../decisions/0021-settings-toml-fills-globals.md).

## Look up

Every public interface has a page. The generated pages come from their source, and a check fails when one differs from it. The guide links to these pages and does not repeat them. The hand-written pages carry snippets that load.

| Page | Covers |
|---|---|
| [library/](reference/library/README.md) | every global, struct, enum and window type of `@atria`: properties, callbacks, fields, values (generated) |
| [library/events.md](reference/library/events.md) | every handler a window may declare, with the global that sends it (generated) |
| [cli.md](reference/cli.md) | `atria`, `msg`, `check`, `report`, `docs`, `completions` and `pinentry-atria` (generated) |
| [lints.md](reference/lints.md) | the lint names, in one table |
| [lints in detail](lints.md) | every `atria check` lint, what it catches and how to fix it |
| [settings.md](reference/settings.md) | `settings.toml`: the conversion of values and the runtime's keys |
| [ipc.md](reference/ipc.md) | the socket protocol behind `atria msg` |
| [environment.md](reference/environment.md) | the environment variables the shell reads and the files it keeps |
| [nixos-options.md](reference/nixos-options.md) | `programs.atria` of the NixOS module (generated) |
| [home-manager-options.md](reference/home-manager-options.md) | `programs.atria` of the home-manager module (generated) |
| [windows in detail](window-behaviour.md) | the runtime's rules for hidden windows, `shown-while`, events, the lifecycle, arguments, groups and fades |
| [`Lists`](lists.md) | counting, filtering and sorting a list from a service |
| [script services](script-services.md) | a global filled by a program, with the line protocol |
| [compositors](compositors.md) | what each backend gives, and the `Hyprland` and `Niri` globals |

`atria docs --out DIR` writes the library and command line pages anywhere, and with `--examples DIR` each global's page also names the examples that import it. In an editor, the comments the library pages come from are what `slint-lsp` shows on hover ([editor setup](editor-setup.md#what-you-see-on-hover)). The [`examples/`](../../examples/) directory has complete configs to read and run, and [`examples/gnotria`](../../examples/gnotria/) is a whole shell.
