# 0016. An activity is a generated element whose `active` probe counts as use; servers and agents live in `Logic` windows

Status: accepted

## Context

Some work is neither a read nor an ask: keep the clipboard history, run a notification server, hold a gamma tint, register an agent. It must act while something says it should, with no flag to forget to clear.

## Decision

- An activity is an element named `<Global><Noun>`, exported from its global's file (`ClipboardHistory`, `GammaLease`, `NotificationServer`, `PolkitAgent`), so completion finds it under the global's name. Its parameters are `in` properties.
- The generated element is a `property <bool> active: G.<activity>(params…)` with an empty `changed active => {}`. The empty handler keeps the compiler from removing the property and evaluates it at instantiation, in hidden and `Logic` windows too. The call reads a probe, and existence is that probe's `has_dependents`.
- The element counts where its window counts ([0014](0014-lifetime-by-reference-work-by-use.md)). Several elements join per parameter by a fold declared on the Rust struct: min, max, union, or any. There is no "latest", because windows have no order.
- Servers and agents, and the activities that must keep working while no layer window shows (`NotificationServer`, `TrayWatcher`, `PolkitAgent`, `PinentryAgent`, `NetworkSecretAgent`, `BluetoothPairingAgent`, `ClipboardHistory`, `GammaLease`), are declared `logic` and placed only in `Logic` windows, which map no surface and always count. The lint `activity-outside-logic` enforces it: an `if` in a hidden layer window does not update.
- The runtime walks `Logic` windows after every command (IPC, keybinding), not only after service updates, so an `if` toggled by a command takes effect at once.
- The generator emits an element-to-global table: importing only an activity element starts and connects its global.

## Consequences

- No activity needs a hidden-window exception, and placing a server is explicit: a config that runs another notification daemon does not place `NotificationServer {}`.
- An activity shows up one frame after a command, which the guide says.
- Cost is one probe per element and nothing at rest.
- A hidden window's activity stops counting; long-lived work belongs in a `Logic` window.

## Alternatives considered

- Per-element demand properties on the global: the last binding wins and the value outlives the element.
- Counting hidden windows: a hidden `on-request` window would hold services for nothing.

See [concepts](../guide/concepts.md) and [lints](../guide/lints.md).
