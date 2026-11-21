# 0035. A headless session runs sway with private buses, directories and virtual input, so tests never touch the user's system

Status: accepted

## Context

A test that reaches the real PipeWire, NetworkManager or the live session bus can change the user's system, and results from real devices differ per machine. Typing into a test display must never reach the user's desktop.

## Decision

- The headless session is a Rust library and command (`atria-headless`, `crates/testing/headless`): the command is for people and scripts, the library for the end-to-end kit and runner. It runs sway headless, or Hyprland nested in a sandbox, with a private runtime directory, private session and system buses and a private state directory. Every process it starts has `ATRIA_TEST_HEADLESS` set to the session's directory; it finds them by that marker and stops them by PID, and removes a session's directory only once no process carries the marker.
- Fakes stand in for what the session lacks: NetworkManager, BlueZ, UPower, power profiles, logind, MPRIS players, tray items, greetd, game controllers, backlight and sysfs, in `atria-headless-fakes`. Audio is a private PipeWire with a null sink and source. Tests set `ATRIA_TEST_*` variables to point a service at fixtures.
- Input comes from `atria-headless-input`: one virtual keyboard and one virtual pointer that live for a whole run. It refuses to connect unless `ATRIA_TEST_HEADLESS` is set and the display socket is inside the session's directory.
- A test never reaches the user's session, D-Bus, systemd or PipeWire; a test that must is `#[ignore]`d and cleans up after itself.
- The same session runs the benchmark (`headless bench`) and measurements (`headless measure`), which are modules of the same crate.

## Consequences

- Screenshots, input and measurements are invisible to the live desktop.
- Hardware paths (a real route in PipeWire, a real seat, logind, a GPU) are covered by unit tests and manual checks only.
- The input tool and the fakes are code to maintain.

## Alternatives considered

- Reading the real system bus, or sharing the runtime directory: tests could change the user's system.
- `wtype` and Slint's testing server for input: wtype's keyboard disappears after every call and cannot combine with pointer steps, and the server's events skip the platform.
- A VM test per check: a boot per check for coverage that needs a real seat, logind or a GPU.

See [testing](../testing.md).
