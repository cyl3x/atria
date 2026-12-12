# Testing

Tests serve two goals: correctness, and keeping the performance budgets ([performance](performance.md)). `just` lists the commands; [running the suites](#running-the-suites) has the ones for tests.

## Layers

1. **Unit tests** in `#[cfg(test)] mod tests` next to the code: parsers, state reducers, layout math, IPC encoding. Keep it pure. `proptest` covers parsers of outside input; commit `proptest-regressions/`.
2. **Service tests**: handlers called as plain methods, `work` as a table, and the actor against a fake daemon on a private bus ([writing a service](development/services.md#testing-a-service)). They cover recovery: the fake disappears and comes back. Timing (backoff, debounce) runs under `#[tokio::test(start_paused = true)]`. A call a test wants slow is held by a gate or a scripted delay that the test opens, never by a wall-clock bound.
3. **UI logic tests** through Slint's testing backend (`i-slint-backend-testing`, pinned to Slint's version): interpreted components with their properties and callbacks set and read, and the runtime's element search. The backend installs its own platform: these cover components and their glue, not `atria-wayland`, and run in test binaries of their own.
4. **End-to-end tests** in the headless session: the runtime with a config on a real compositor. They check rendering, input, placement, scale and latency, and are `#[ignore]`d in a plain `cargo test`.

**The shared kit** (`crates/testing/support`) holds what service tests need: `PrivateBus` (a `dbus-daemon` of the test's own, with activation through `with_services` and `stop` and `restart` at the same address), `Running` (a service under the actor runtime), `until` (waits for a value to match, in real time, at once on a paused clock), `Properties` (what a window would show of a global) and `FakePlatform` (the platform a service calls through its `Ui`).

**A fix's test and untrusted input.** A fix comes with a test that fails without it: revert the fix locally, run the test, restore. A test of hostile input runs where it enters, at the size that hurts (a megabyte title, ten thousand menu entries), and fails without its guard. Anything that could hang runs on a thread that reports within a timeout; the icon loader is tested with FIFOs and symlinks to `/dev/zero`. Two clients on the private bus (one the sender, one listening with a match rule) test that notification signals reach the sender only.

**Debug info.** The dev profile keeps line tables for atria's crates and none for dependencies; for a debugger, `CARGO_PROFILE_DEV_DEBUG=true cargo test -p <crate>` in a target directory of its own.

## Generated files

A service's `ui/<name>.slint` has a `check_generated` test, and a failing check names the fix. To bless, `just update` runs `tools/update-reference.sh`, which rewrites every generated file (the services' `ui/`, `lists.slint`, `lib.slint`, the reference pages, the crate diagram; `--options` the option pages), and `ATRIA_TEST_BLESS=1 cargo test -p atria-<name>` rewrites one service's file. The runtime's tests hold the library files, the reference pages and the names the runtime reads from the library: each enum table it decodes by variant name equals the compiled library's enum, and every global property it reads or writes exists with the type it expects, so a rename fails the tests.

## What CI enforces

`nix flake check` runs these, and CI runs them one runner each or together:

| Check | Holds |
|---|---|
| `fmt`, `clippy` | `cargo fmt` and clippy with warnings as errors. |
| `tests` | `cargo test` over the workspace, which includes each service's `check_generated` test. |
| `features` | The library without its `cli` feature, and the crates that depend on it that way. |
| `vendor` | The patch series applies to the pinned sources. |
| `repo` | What the repository keeps by hand: shell scripts, PAM files, unused dependencies, the plugin's manifests, the Markdown links. |
| `docs` | The generated reference pages, the crate diagram in `docs/architecture.md` and the IPC and environment pages match the code (the tests that read `docs/`, run `--ignored`), and every whole-config snippet of the guide passes `atria check --deny-warnings` (`tools/check-docs.py`). |
| `options-doc` | The NixOS and home-manager option pages match the modules. |
| `modules`, `modules-eval`, `config-check`, `greeter-session` | The modules evaluate on the baseline nixpkgs, and what they write loads. |
| `atria`, `headless`, `pinentry`, `lock-auth` | The package builds (the baseline build and its relink), the session tools build and shellcheck, and the helpers link only what they should. |
| `dev-shell` | `cc` and `clang` compile in the development shell, which cargo's build scripts need. |
| `end-to-end`, `e2e`, `bench` | The end-to-end shell and the end-to-end binaries in headless sessions, and the benchmark's gates ([below](#end-to-end-tests), [Benchmark](#benchmark)). |
| `greeter-vm`, `lock-vm`, `polkit-vm` | The greeter, the lock and the Polkit agent with real PAM, logind and polkitd in a VM. |
| `forward-end-to-end`, `forward-lock-vm`, `forward-greeter-vm`, `forward-modules-eval` | The baseline build relinked to the current channel's libraries, with its compositors and NixOS. They run nightly (`nightly.yml`), against the newest `nixos-unstable`. |

On `main`, CI runs every check through Nix. A pull request runs `clippy`, `tests` with `e2e` on one build, and `docs` with cargo in `nix develop .#ci` (`tools/ci-cargo.sh`) on the target `main` cached, so only what the change reaches is compiled; `tests` covers `headless` there, and the rest run through Nix. The `atria` job builds the package once and puts it into the binary cache, and the checks that include it fetch it. A pull request that changes only Markdown runs `docs` and the repository checks.

`just update` rewrites the generated files that `tests` and `docs` compare ([generated files](#generated-files)); a failing check names it.

A failed `e2e` ends its log with one line per failed run; CI uploads its report and evidence as the `e2e-evidence-e2e` artefact (7 days).

## Running the suites

| Recipe | Runs |
|---|---|
| `just test` | the unit, service and UI tests (layers 1 to 3); end-to-end tests stay ignored |
| `just test e2e [FILTER…]` | the end-to-end suites in a pool of headless sessions |
| `just test gate TEST…` | the stability gate: 20 repeats under load, a flaky run fails |
| `just test watch TEST…` | the tests one by one in one session you can watch |
| `just test hyprland` | the Hyprland end-to-end tests |
| `just test bench` | [the benchmark](performance.md#the-benchmark) |
| `just update` | the generated files ([above](#generated-files)) |

`cargo clippy --all-targets -- -D warnings` is the lint. The end-to-end tests need a headless session ([below](#headless-session)); the recipes run `e2e-run` (the binary of `atria-e2e-runner`), which starts a pool of them and runs each test as its own process in a free one. What the recipes pass through:

```sh
cargo run -p atria-e2e-runner -- [--sessions 4] [--suite NAME,…] [--skip WORD] [FILTER…]
cargo run -p atria-e2e-runner -- --repeat 20 --load 8 --strict TEST     # the stability gate
```

- **What it runs.** The runtime's `e2e` suite, every `headless*` suite and `atria-protocols:gamma` (`--suite` takes `package:target`, a package or a target; `FILTER` words match test names, `--skip` drops them), built first unless `--no-build`.
- **Sessions.** `--sessions N` (default 4; sway, or Hyprland with `--compositor hyprland`), as the steps by hand below. Ctrl-C and any error stop them and remove their directories (the run's prefix only).
- **Failures.** A failed test is retried once; passing then makes it **flaky**: listed apart, never counted as passed (`--strict` fails the run on one). A test that missed a timing budget (`Shell::budget`) is decided by a run of its own after it. A failed run's `e2e/` directory is copied to `--artefacts`, then deleted; the report lists each failed run: test, panic line (or `timed out after N s`), evidence directory. Nothing starts at 80 % of the runtime tmpfs; `--timeout` (180 s) ends a hung test.
- **Watching.** `--watch FILTER…` runs the tests one by one in one session with the view started, in the foreground with `--nocapture` and `ATRIA_TEST_PAUSE=1`; no timeout, no retry; excludes `--sessions N`, `--repeat`, `--load`, `--bins`.
- **The gate.** `--repeat N` runs each test N times with no retry, `--load K` keeps K busy loops at `nice -n 19`; `--report FILE` writes the counts and each run (with its `note` and `evidence`) as JSON.
- **The tray's `a_libappindicator…` test** needs `ATRIA_TEST_TRAY_INDICATOR` (a Nix build): `just test e2e` skips it without one, and `--skip a_libappindicator` does by hand.

By hand, one binary in a session (the runner does all of this):

```sh
headless -n NAME start  # 1920×1080 at scale 1
headless -n NAME fakes  # for configs with system services
headless -n NAME run sh -c 'unset ATRIA_INPUT_METHOD; cargo test -p atria --test e2e -- --ignored'
cargo build -p atria-lock-pam --features test-confdir --bins  # the test finds its helper beside it
headless -n NAME run cargo test -p lock-shell --test headless -- --ignored
headless -n NAME stop
```

- **Scale and input method.** The runtime's suite assumes the session as `start` makes it (a test that needs another scale sets it on its output) and `ATRIA_INPUT_METHOD` unset.
- **Binaries beside the session.** `headless fakes` and the tests call `headless-fakes` and `headless-input` from the `PATH`: build them (`cargo build -p atria-headless-fakes -p atria-headless-input`), start the fakes with `HEADLESS_FAKES_BIN=$PWD/target/debug/headless-fakes` and put `target/debug` first on the run's `PATH`.
- **Order and parallel sessions.** A binary that starts fakes of its own, or would see the session fakes' tray items, runs before `headless fakes`; the lock test adds and removes outputs, so it runs last. Sessions started with `-n a`, `-n b`, … are independent. The flake check runs `e2e-run --bins FILE` on the binaries it built, with no cargo.
- **Ignore reasons.** An ignored test says why: `end-to-end: …` runs in a session, `measurement: …` is a timing that belongs to [the numbers](performance.md), `manual: …` needs a person. `tools/check-e2e-tests.py` checks it.
- **Never the live desktop.** A test that starts a shell, types or locks refuses to run outside a headless session.

## Test configs

Every feature has a test config, and it is its example: a small, commented `.slint` config under `examples/features/<feature>/` that exercises exactly that feature, with a header written as a how-to (what it shows, how to run it, what to try, which parts are test hooks). That covers every service's global and the library's features (a layer window per anchor and layer, popups, settings, building blocks), apart from the `FrameClock` global. There is one copy: the tests run what a reader copies. What only the tests need (the `test-…` namespaces, `accessible-id`s) is marked in the header and costs nothing in a copy.

A feature is done when its test config exists, passes `atria check --config DIR --deny-warnings`, and its tests pass.

**What a new built-in service ships:**

- its tests: unit tests for the projection and the parsing, a service test against a fake of its backend including the backend going away and returning, the generated-file test;
- a feature config, `examples/features/<name>/shell.slint`;
- a use in the end-to-end shell, `tests/e2e-shell/`;
- a headless fake, if it has a daemon, in `crates/testing/headless-fakes`, with the scenario key documented in `scenarios/laptop.toml`. A service whose backend is a directory or a socket takes its path from its config, and the session points an `ATRIA_TEST_*` variable at the fake's ([rules](#rules)).

**Style of a test config.** A test config is a how-to, not the shell's look; it may concatenate text, and it needs no theme:

- **Colours and fonts:** Slint's `Palette` (`import { Palette } from "std-widgets.slint"`), no theme global of its own, and no hex colour except where the colour is what the config shows.
- **Sizes:** literal, in points; a hairline border is `1px`.
- **Text:** plain English; concatenation, interpolation and a text with no `@tr` are allowed: the configs are not translated.
- **What every config keeps:** `in`, `out` or `in-out` on what crosses a component boundary, layouts over `x` and `y`, `accessible-role` and `accessible-label` on controls, and an `accessible-id` on what a test uses.

**The configs that are not examples** live in `tests/configs/`: the `lint-<rule>` configs (each shows one lint, so its test asserts the lint and its help text) and `bench` (the dock the benchmark adds to the end-to-end shell). `tests/e2e-shell/` is the end-to-end fixture, not an example: it uses most library globals, and tests and budgets are measured on it, so its look changes only with what they need; `examples/greeter/` is the greeter config, `examples/{gnotria,cytria,noctria}/` the full shells, each started by a smoke test, `examples/custom-service/` the template for a service of your own, and `examples/lock-shell/` the runtime with a fixed lock password.

## Headless session

A private sway that nothing on the user's desktop can see, for screenshots, input and measurements; nothing a test does in it can change the user's system ([ADR 0035](decisions/0035-headless-session.md)). It is the crate `atria-headless` (`crates/testing/headless`): a library (the kit and the runner use it) and the `headless` command, on the development environment's `PATH`. `measure` and `bench` are its modules.

### Commands

`headless [-n NAME] COMMAND`; the session is `$XDG_RUNTIME_DIR/atria-headless/NAME/` (default name `default`).

| Command | Does |
|---|---|
| `start [--scale S] [--outputs N] [--gpu [NODE]] [--hyprland \| --niri]` | sway (or [Hyprland](#hyprland), or [niri](#niri)) with the headless backend and the pixman renderer, N outputs of 1920×1080 at scale S (default 1 and 1), no Xwayland, and PipeWire. `--gpu` renders sway on a GPU render node with the GLES renderer: clients get that device's dmabuf feedback and Mesa loads the real driver, not llvmpipe, for memory and power numbers that match a desktop. Still offscreen. |
| `stop` | ends the clients (SIGTERM, 5 s at most, then SIGKILL), then the rest; keeps logs and artefacts |
| `list`, `status` | every session; the display, outputs and processes of one |
| `run CMD…`, `spawn CMD…` | run inside the session, in the foreground or in the background with a log in `log/<cmd>.log` |
| `shot FILE ["X,Y WxH"] [--wait S]` | a screenshot of all outputs or a region, in logical coordinates; the image has physical pixels |
| `input STEP…` | input from one virtual keyboard and pointer: `press KEY`, `release KEY`, `key KEY` (an xkb keysym), `move X Y`, `click\|down\|up [button]`, `scroll N`, `sleep S` |
| `fakes [--stop \| SCENARIO]` | the fake services ([below](#fake-services)) |
| `measure [--idle S] CMD…` | runs `CMD` (atria) and reports its first frame, idle wakeups and CPU over `S` seconds (30), memory and threads |
| `bench …` | [the benchmark](#benchmark) |
| `watch` | a read-only VNC view (`wayvnc`) on `runtime/vnc.sock`, which only you can open; prints the socket and `vncviewer SOCKET` (TigerVNC 1.11 or later); ends with the session |
| `lock-shell [--stop \| CONFIG]`, `grab [--greedy \| --stop]`, `keyboard --hold \| --release` | the [walk](#walks) tools |

`start` prunes stopped sessions, oldest first, while they exceed `HEADLESS_KEEP_MB` MiB (256), and refuses to start with less than 64 MiB free there.

### What is private, what is real

| | In the session |
|---|---|
| Compositor | its own sway. Its seat has no keyboard or pointer until `input` creates them |
| `XDG_RUNTIME_DIR` | `<session>/runtime`: the display, sway's socket, the session bus, PipeWire's socket, atria's IPC socket |
| PipeWire | its own, with a config `start` writes and loads by absolute path, so no drop-in from `/etc` or the home directory applies. No session manager and no device modules: nothing opens ALSA, Bluetooth or a camera. A stereo null sink `atria-null-sink` and a mono null source `atria-null-source` are the defaults. Clients can make streams and links, but without a session manager nothing configures or links a stream: do what WirePlumber would by hand |
| Session bus | private, at `<session>/runtime/bus`, without service activation (the system's session services would write to the real home directory) |
| System bus | private (`DBUS_SYSTEM_BUS_ADDRESS`), without activation: system services show as unavailable until `fakes` starts fake ones on it |
| `XDG_STATE_HOME` | `<session>/state` |
| Real | `HOME`, `XDG_CONFIG_HOME`, `XDG_CACHE_HOME`: fonts and fontconfig as on the desktop |

`stop` removes the session's runtime directory, `state/` and each end-to-end shell's directories, and keeps `log/` and the end-to-end artefacts.

### Rules

Each keeps the session off the live desktop:

- Clear `WAYLAND_DISPLAY`, `SWAYSOCK`, `I3SOCK`, `DISPLAY` and the bus addresses before starting the private buses: services they activate inherit it, and a portal once drew file choosers on the user's screen.
- sway hands its display to the private bus with `dbus-update-activation-environment`, never with `--systemd`, which would rewrite the live user manager's environment. A caller's `NOTIFY_SOCKET` is unset.
- Every process the session starts carries the marker `ATRIA_TEST_HEADLESS=<session dir>`, and `stop` kills only by that marker, by PID: SIGTERM, then SIGKILL after 5 s with the marker read again. A directory is removed only once no process carries its marker; a `start` that fails or is interrupted stops what it began; `list` shows processes whose directory is gone as `orphaned`, and `stop -n NAME` ends them. Never `pkill` by name: it hits the live shell.
- The `ATRIA_TEST_*` variables in [environment](guide/reference/environment.md), and `GREETD_SOCK`, point a service at the fakes' stand-ins (rfkill, `/dev/input`, hwmon, the backlight, the kernel's uevents, greetd); without one the service does not start or is unconfigured. `env.rs` says what each is for.
- Input comes from one virtual keyboard and pointer per run. A keyboard created per call (wtype) disappears after it, which a client sees as an unplugged keyboard; a pointer created per call never enters a surface.
- EGL clients fall back to llvmpipe there: a shell with `ATRIA_RENDERER=gpu` measures llvmpipe, not the GPU, unless the session started with `--gpu`. The shell draws in software by default and loads no GL driver.
- A seat without a keyboard or pointer is normal there. Some clients crash on it; test EGL with `glmark2-es2-wayland`.

### Hyprland

`headless start --hyprland` makes Hyprland 0.57 the compositor, nested in a headless labwc; buses, PipeWire, fakes, `input` and `shot` are as for sway. `ATRIA_HYPRLAND` and `ATRIA_LABWC` name the binaries, else `PATH`. `--outputs N` adds monitors; `start` holds a virtual keyboard, since Hyprland gives no surface the keyboard on a seat without one. `Session::compositor()` says which runs; `hyprctl` and `bind` serve Hyprland, and `swaymsg`, `freeze_compositor` and `sway_socket` fail with a message there. The tests are `hyprland::` in the runtime's suite, skipped in a sway session. A Hyprland stopped by its pid makes the service `restarting`, continued `available`; a real exit ends the shell. It is tested against a real Hyprland 0.57.1, nested and headless: windows, workspaces, every action, keyboard layouts, the `Hyprland` global, and a Hyprland that stops answering or is gone.

- **Keyboard layouts:** the config and the virtual keyboard both have `us,de` (`ATRIA_TEST_KEYBOARD_LAYOUTS`, in the session's `env`): Hyprland keeps the keymap a keyboard uploads, and a switch needs two. Typing uses the first; a sway session stays on `us`.
- **Fakes** run the same, and none needs sway; no test drives the pad's desktop mode there.
- **The sandbox:** Hyprland and labwc run only in user, mount and PID namespaces with a fresh `/dev` and a private HOME; the crate's `sandbox.sh` checks each and refuses to start when one fails, and the runtime directory is a short `/tmp/ahy.XXXXXX`. labwc is the parent because aquamarine binds `xdg_wm_base` at version 6 whatever the parent offers, which sway 1.12 (5) kills.
- **Not covered:** Hyprland before 0.57.1 (0.54 is the stated minimum), and `keep_outputs`' scale and power.

### niri

`headless start --niri` makes niri 26.04 the compositor, nested in the same sandboxed labwc as Hyprland; buses, PipeWire, fakes, `input` and `shot` are as for sway. `ATRIA_NIRI` and `ATRIA_LABWC` name the binaries, else `PATH`. niri nested has one output (`winit`, the size of its parent's window), so `--outputs` must be 1; `--scale` sets that output's scale. `Session::compositor()` says `Niri` from the session's `NIRI_SOCKET`; the kit's `Compositor` has `Niri` too. `Session::niri(args)` runs `niri msg`; the kit reads outputs, workspaces and windows from it, and `bind`, `create_output`, `unplug_output`, `swaymsg` and `freeze_compositor` fail with a message there. The tests are `niri::` in the runtime's suite (`just test niri`), skipped in another session: windows, workspaces, every action, keyboard layouts, the overview, `Niri.action` and a stale `NIRI_SOCKET`.

- **Backend:** niri picks the winit backend when `WAYLAND_DISPLAY`, `WAYLAND_SOCKET` or `DISPLAY` is set and the TTY backend (libseat, DRM) otherwise; there is no fallback from one to the other. The stack script never passes `--session`, which removes those variables. It runs inside the Hyprland sandbox all the same.
- **Tiled windows** have no position in niri 26.04, so the kit places a tiled one at 0,0; only a floating window's geometry is checked.
- **Layout ids** (`us`, `de`) need the xkb registry on the machine: `XKB_CONFIG_ROOT` names one where the machine has none.
- **Config:** `niri.kdl` in the session: `us,de` layouts, no animations, no hot corners, no startup overlay.
- **Recordings:** `crates/services/niri/tests/fixtures/` has niri 26.04's replies and event lines from a nested session (three windows on two workspaces, one floating), which the service's tests replay: `reply-*.json` are raw replies, `events-*.jsonl` the lines of an `EventStream` connection after each action. `crates/testing/headless/fixtures/niri/reply-outputs.json` is the one the kit reads.

### Fake services

`headless fakes [SCENARIO]` runs servers that play the daemons the services talk to, so bars and panels can be seen and clicked against realistic data. A daemon has one fake. Where it is shared (`network`, `logind`, `polkitd`, `greetd`, `backlight`, `rfkill`, `power`'s power profiles, public modules of the `atria-headless-fakes` library) the service's own tests serve it on their private bus or socket, with the controls a test needs beside the scenario's. A fake runs only in a session and connects only to its bus sockets.

A scenario, given by its name or a path, is a TOML file: each section starts one fake; a section left out leaves that service absent. `scenarios/laptop.toml` is the default (a laptop on battery at home, on Wi-Fi with a VPN and a WireGuard tunnel, a headset, music, two tray applications); `greeter.toml` has greetd and logind alone; `slow-sensor.toml` has one sensor whose read takes 50 ms. Commands change the fakes' state as the real daemons would, with their signals, and `busctl --system introspect` works on them:

- **NetworkManager:** devices, access points, saved and active connections, a VPN and WireGuard. Activating steps through the device states; a missing or wrong password leaves the device waiting for a secret, which the registered secret agent supplies (`network.rs` has the rest).
- **BlueZ:** one adapter and its devices behind the object manager. Discovery finds devices in range, pairing asks the registered agent the way the device pairs (`bluetooth.rs`).
- **rfkill:** one Bluetooth radio, unblocked, on the socket `ATRIA_TEST_RFKILL` names; `headless-fakes rfkill block|unblock|status`.
- **UPower and power profiles:** line power, a battery that drains or charges once a minute, peripherals, the display device; the profiles under both names. `headless-fakes upower set PERCENTAGE STATE [DEVICE]` sets a charge and a state and announces the change. `HEADLESS_FAKES_STILL=1` in the environment of `fakes` holds the battery and the players still, as the benchmark does so that its idle window sees no data change.
- **MPRIS:** players with covers made up in `<session>/fakes`, a position that moves while playing, and the next track when one ends.
- **Tray:** `StatusNotifierItem`s with icons by name or pixels, tooltips and dbusmenus with separators, checkboxes, radio groups and submenus.
- **logind:** `CanPowerOff` and the others from the scenario; the power actions are logged and do nothing. One session answers `GetSessionByPID` for any process. `headless-fakes logind lock|unlock|suspend|resume|sleep|wake|log|clear` (`logind.rs`). `SetBrightness` writes the backlight fake's file and sends its uevent.
- **polkitd:** takes `RegisterAuthenticationAgent` (a second agent is refused, as polkitd does), `UnregisterAuthenticationAgent` and `AuthenticationAgentResponse2`, and logs them. `headless-fakes polkit request|cancel|log|clear` (`polkitd.rs`).
- **greetd:** on `greetd.sock` in the session's runtime directory, with greetd's protocol. Every user logs in with the scenario's password; a session it is asked to start is logged. The users are the machine's, from its passwd file.
- **Game controllers:** sockets in `input/` of the runtime directory stand in for `/dev/input`. `headless-fakes pad plug|unplug|press|release|tap|stick|status` (`pad.rs`). Desktop mode's virtual pointer and keyboard go to the session's sway.
- **Backlight and hwmon:** directories in the runtime directory stand in for `/sys/class/backlight`, `…/leds` and the hwmon tree, and `backlight.sock` for the uevents. `headless-fakes backlight set NAME VALUE`. A sensor with `read-ms` is a named pipe answered after that long, so a read blocks as a driver's does (`hwmon.rs`).

**Every fake** answers the same ops on one JSON control socket (`headless-fakes/src/control.rs`): its `calls`, a `fail` or `delay` of a member or property, `vanish`, `back` and `reset` (the syntax is there); the command line takes them as words (`headless-fakes all reset`).

Not faked: traffic rates come from the machine's `/proc/net/dev`, where the fakes' interfaces do not exist.

## Test hooks

The `ATRIA_TEST_…` variables are for the tests and the private [headless session](#headless-session); a config and a session you use never set them. Most point a service at a fake instead of the machine.

| Variable | Does |
|---|---|
| `ATRIA_TEST_MODE` | `1` starts the shell in test mode, where the `elements`, `activate` and `tap` requests of the [IPC](guide/reference/ipc.md) work. |
| `ATRIA_TEST_HEADLESS` | Names the headless session. Set, it keeps the `Pad` service off unless `ATRIA_TEST_PAD_CONTROLLERS` is set and the Wayland display is the session's. |
| `ATRIA_TEST_COMPOSITOR` | `1` on the processes of a nested session's compositors (the sandbox, labwc, Hyprland or niri): `headless stop` ends them after the session's clients. |
| `ATRIA_TEST_NIRI` | Written by `headless start --niri` into the session's record: the niri binary, which the session's IPC calls run as `niri msg`. |
| `ATRIA_TEST_HYPRCTL` | Written by `headless start --hyprland` into the session's record: the `hyprctl` beside the session's Hyprland, which the e2e kit runs. |
| `ATRIA_TEST_BACKLIGHT_SYSFS` | Replaces `/sys/class/backlight`, the backlight devices. |
| `ATRIA_TEST_BACKLIGHT_UEVENTS` | Replaces the kernel's uevents, as a Unix socket. |
| `ATRIA_TEST_LEDS_SYSFS` | Replaces `/sys/class/leds`, the keyboard backlights. |
| `ATRIA_TEST_RFKILL` | Replaces `/dev/rfkill`, as a Unix socket. |
| `ATRIA_TEST_SYSTEM_SYSFS` | Replaces `/sys`, where the `System` service reads sensors. |
| `ATRIA_TEST_GREETD_PASSWD` | Replaces `/etc/passwd`, where the greeter finds the users to list. |
| `ATRIA_TEST_PAD_CONTROLLERS` | Replaces `/dev/input`, as a directory of sockets. |
| `ATRIA_TEST_KEYBOARDS` | Replaces `/dev/input` for `Keyboard`'s locks, the directory of keyboard event devices. |
| `ATRIA_TEST_KEYBOARD_LAYOUTS` | The layouts, comma separated, of the headless session's virtual keyboard (`us` by default); typing uses the first. |
| `ATRIA_TEST_TRAY_INDICATOR` | The status notifier program the tray's end-to-end test starts and watches. |
| `ATRIA_TEST_PAM_CONFDIR` | The directory the test build of the lock's helper reads its PAM stacks from. |
| `ATRIA_TEST_PAM_MODULES` | The directory of Linux-PAM's modules the lock's tests load. |
| `ATRIA_TEST_TIMEOUT_MS` | How long an end-to-end expectation waits, in milliseconds; 5000 by default. |
| `ATRIA_TEST_TIMING` | `report` makes the end-to-end timing gates print instead of failing. |
| `ATRIA_TEST_SLOW_MS` | The end-to-end kit pauses this many milliseconds after each action it takes (input, taps, calls, windows it opens), for watching a test; unset or 0 is no pause. |
| `ATRIA_TEST_PAUSE` | Set (and not `0`), a failing end-to-end test prints its session's name and waits for Enter on stdin before its shell ends; end of input resumes at once. |
| `ATRIA_TEST_BLESS` | Set, a test that compares a generated file with its committed copy writes the file first ([generated files](#generated-files)). |
| `ATRIA_TEST_ICONS_CWD_PROBE` | Marks the child process of an `Icons` test that checks the working directory is never searched for icons. |
| `ATRIA_TEST_ICONS_INHERITS_PROBE` | Marks the child process of an `Icons` test that checks a theme inherited at the second level is searched; holds the icon's expected path. |
| `ATRIA_HYPRLAND` | The Hyprland binary of the test session; without it, `Hyprland` on the `PATH` ([Hyprland](#hyprland)). |
| `ATRIA_NIRI` | The niri binary of the test session; without it, `niri` on the `PATH` ([niri](#niri)). |
| `ATRIA_LABWC` | The labwc binary Hyprland or niri of the test session nests in; without it, `labwc` on the `PATH`. |

## End-to-end tests

`crates/testing/e2e` (`atria-e2e`, no async runtime) starts a shell in the headless session and drives it the way Playwright drives a page ([ADR 0036](decisions/0036-e2e-through-slint-and-compositor.md)): elements are found and read over IPC, and keys and clicks go through the session's virtual keyboard and pointer, so focus, input regions, placement and scale are the compositor's. The tests are in `crates/runtime/atria/tests/e2e.rs`, its `e2e/` directory of configs, and other crates' `tests/`. A test reads like this:

```rust
#[test]
#[ignore = "end-to-end: runs in a headless session (docs/testing.md)"]
fn the_calculator_copies_its_answer() {
    let shell = Shell::start(SHELL, repo("tests/e2e-shell"));
    let calculator = shell.window("atria-calculator");
    calculator.wait_until_listed();
    let opened = shell.opens(&calculator, || shell.call("calculator", &[]));
    shell.budget("the calculator opens", opened, CALCULATOR_OPENS);
    expect(&calculator).to_have_keyboard();
    shell.keyboard().type_text("6 * 7");
    expect(calculator.id("answer")).to_have_text("= 42");
    shell.keyboard().key("Return");
    expect(&calculator).to_be_hidden();
    assert_eq!(shell.clipboard(), "42");
}
```

**The kit.**

- `Shell::start(binary, config)`, or `Shell::builder(binary, config).env(k, v).arg("--hot").start()`, starts the shell with `ATRIA_TEST_MODE=1` and waits until its IPC answers and the config is loaded. `.config_may_fail()` waits for the IPC only, for a config that does not compile: its error window (namespace `atria-error`, elements `title`, `message`, `hint`) is `shell.window("atria-error")`, which `expect(&window).to_be_shown()` sees. Its `HOME` and XDG directories are a fresh `<session>/e2e/<test>-<n>/`, so frecency, caches and the user's applications never leak in; its output is `shell.log` there.
- `shell.call`, `show`, `hide`, `reload()`, `stats()` (each window in `msg stats --json` has `first_frame_ms` and `last_frame_ns`, the `CLOCK_MONOTONIC` of its last commit, or, for a window that starts hidden, `shown_frame_ns`, its first commit since it was last shown; `placement` is what the window asked the compositor for), `why(global)`, `wait_until_available(global)`, `window(namespace)`, `keyboard()` (`type_text`, `key`, `chord`, `press`, `release`), `pointer()` (`move_to`, `click`, `press`, `release`, `scroll`), `clipboard()` (`wl-paste`), `first_frame(&window)`, `opens(&window, action)`, `budget(name, measured, limit)`, and the ways a shell ends: `kill`, `terminate`, `quit`, `wait_for_exit`. A shell that ends before the test does, other than through these, fails the test, as does a query it does not answer: a crash never reads as an element that is gone.
- `Window` finds `id(…)`, `label(…)` and `role(…)` locators. A `Locator` queries `elements` again on every use: `element()` waits for exactly one match and fails at once when several match; `text()`, `value()`, `label()`, `count()`; `hover()`, `click()`, `click_with(Button)`, `click_at(across, down)`, `scroll(notches)` act with the real pointer at the element's centre; `tap()` needs `ATRIA_TEST_MODE`; `activate()` runs the accessible default action over IPC, for what real input cannot reach.
- `expect(…)` retries every 20 ms (5 s; `ATRIA_TEST_TIMEOUT_MS` overrides) and fails with what it expected and last saw: `to_have_text`, `to_be_visible`, `to_be_hidden`, `to_be_absent`, `to_have_count` on a locator; `to_be_shown`, `to_be_hidden`, `to_be_absent`, `to_have_keyboard` on a `&Window`. `to_be_hidden` needs what it denies: a locator that matches nothing, or a window the shell does not list, fails it, so a renamed id never passes it. A key sent before a layer surface has the keyboard goes elsewhere: wait for `to_have_keyboard` first. `eventually(what, || bool)` is for the rest.
- `Session::require()` is the session a test runs in, without a shell: windows and overlays of the kit's own clients, a text-input client, a second input method, the clipboard, key binds, outputs and their pixels, the sound server's streams and logind's recorded actions (`crates/testing/e2e/src/session.rs`).
- **`freeze_compositor()`** stops the session's sway until the returned guard drops: nothing it draws, configures or answers moves, so a window made now never draws, and the shell's Wayland requests that wait for an answer wait for the guard too. The shell is asked only what it answers by itself (IPC) meanwhile. It tests a reload before a window draws and the lock with the compositor stuck.
- `session.fakes()` (or `shell.fakes()`) is the typed client: a handle per fake with the typed method of each command (`upower().battery(42, BatteryState::Discharging)`) and `calls()`, `fail(…)`, `delay(…)`, `vanish()`, `back()`; `expect(session.fakes().logind()).to_have_called("Suspend").times(1)` retries. `fakes(args)` and `try_fakes` run `headless-fakes ARGS` as text.

- **`shell.events()`** reads the shell's test events: facts inside it (a drag's state, a window shown, a demand counted, a hold) that a test waits on instead of counting log text. `mark()` takes the latest point; `mark.wait_for(name)`, `wait_for_with(name, |fields| …)` (the first match after the mark, patient as `expect`), `count`, `count_with` and `none_within(name, duration)`. A timeout lists the events seen; names are in `events.rs`. `log_count` stays for what the shell says to a user (a warning).

The kit has no fixed sleeps. A test's own fixed wait is a negative check (nothing happened within X, which a slow machine can pass early) or the measurement itself (a fade's opacity a given time after it started); a positive check waits with `eventually` or `expect`, on a test hook where the shell has one (`armed` on the secret, chooser and pinentry dialogs).

**Hooks are `accessible-id`s**, like Playwright's test ids: a config gives what a test uses an `accessible-id`, and `accessible-label` stays what a person should hear. An element's `checked` is `None` until it is `accessible-checkable: true;`.

**The session at a test's start:** one output at the default scale, workspace 1 shown and focused; `Session::require()` puts the workspaces and focus back when the test ends (`session.rs`).

**The fakes after a test:** they go back to their scenario's state when the next test takes the session, so a test puts nothing back (`fakes.rs`).

**Clicks.** `click`, `hover` and `tap` wait for a still target, then aim at an estimated place and correct a miss up to three times (`place.rs`).

**Timing.** `budget` prints `e2e timing <name>: <ms> ms (budget <ms> ms)` and fails the test over the limit, unless `ATRIA_TEST_TIMING=report`, which only prints. The budgets are generous on debug builds; [performance](performance.md) has the numbers that count, from release builds.

**Watching a test.** `ATRIA_TEST_SLOW_MS=N` pauses N ms after each action the kit takes; `ATRIA_TEST_PAUSE=1` makes a failing test print its session's name and the line that reaches its shell, then wait for Enter on stdin (end of input resumes) before the shell goes.

**A failed test keeps its evidence** in the shell's directory, which is printed with the last 30 lines of `shell.log`: `screenshot-<output>.png` for each output that is on (best effort, with a timeout: a stuck compositor does not hang the report), `stats.json`, `elements-<namespace>.json` for each shown window, and `actions.log`, every action and expectation with milliseconds since the shell started. A run has one session and a fresh shell per test.

### Test mode

An end-to-end test sees through Slint and acts through the compositor. A shell started with `ATRIA_TEST_MODE=1` (read at startup) answers the requests below; without it they are refused, and no event is recorded.

- **`atria msg test-events [--after SEQ] [--json]`** prints the events recorded after number SEQ and how many the ring (1024) dropped. An event is a `tracing` event with the target `atria_test`, recorded by a layer that exists only in test mode (`RUST_LOG` has no say).

- **`atria msg elements NAMESPACE [--id I] [--label L] [--role R] [--output O] [--json]`** lists the elements of that namespace's windows, shown or hidden, that have an accessible role: role, label (with its `#id`), value and geometry in logical pixels relative to the window's surface, to find what to select and to debug a selector.
- **`Request::Activate`** (IPC only) runs the default action of the one element a selector names and skips Wayland. None or several matches is an error that says how many.
- **`Request::Tap`** (IPC only) puts a finger down and lifts it at a point of a window, as a touch screen would, since headless compositors have no touch device.

Keys and clicks go through the session's virtual devices, not IPC. `headless input` removes its devices when it ends, which ends the pointer's enter: read `pointer` while the steps still run.

## Media

`just update media EXAMPLE_DIR OUT_DIR` makes an example's README pictures from its flow file; the tool's own docs are in `crates/testing/e2e/examples/media/main.rs`.

## Walks

A walk is a session in which a config runs against the fakes, to see what a lock or a polkit request does with it without touching the desktop, PAM, logind or polkitd. The tools (`examples/lock-shell`) refuse to run outside a headless session and are not in the package.

The commands are the [session's](#commands) and the [fakes'](#fake-services), with two more:

- `headless lock-shell CONFIG` runs the runtime with a PAM stack that takes the fixed password `open-sesame` and a fake polkit helper that takes it; `--stop` ends it. `headless start --outputs 2` shows a lock on each output.
- `headless grab [--greedy]` runs a client that takes the keyboard; `--greedy` maps again whenever it loses it.

**A held keyboard.** `headless input` makes its virtual keyboard when it starts and removes it when it ends, so between two calls the seat has none: sway sends `leave` and `Surface.keyboard-focused` reads false in every window, which looks like a config bug. A walk that reads it between inputs runs `keyboard --hold` first.

```sh
headless -n walk start --outputs 2
headless -n walk fakes
headless -n walk keyboard --hold
headless -n walk lock-shell ~/.config/atria
headless -n walk run headless-fakes logind lock
headless -n walk shot lock.png
headless -n walk input key o key p key e key n key minus key s key e key s key a key m key e key Return   # the fixed secret
headless -n walk keyboard --release
headless -n walk stop
```

Any other text is a wrong password, which the lock counts (five make it wait). `headless-fakes logind suspend` prints once the lock released its sleep inhibitor, which it does after its windows drew, or after 2 s. A keyboard walk runs `grab` after the lock: `Lock.keyboard-elsewhere` stays false for a plain grab and shows after `--greedy`. A polkit walk runs `lock-shell` on a config that imports `Polkit`; `headless-fakes polkit request --message "…"` opens the dialog.

**The session check.** `lock-shell` runs only when `ATRIA_TEST_HEADLESS` names a directory, `WAYLAND_DISPLAY` in `XDG_RUNTIME_DIR` is a socket inside it or inside what its `runtime` link leads to (symlinks followed: `atria_headless_input::session_dir`, which the end-to-end kit and `headless-input` make too) and `DBUS_SYSTEM_BUS_ADDRESS` is that directory's `system-bus`. The fake helper refuses a bus whose path is not a headless session's.

**Pinentry** has three levels: `cargo test -p atria-pinentry` covers the Assuan parser and responder and the whole service against a client of the test's own on a temporary socket; a headless test runs real `gpg` (needs `gpg`, `gpgconf` and `headless-input`) with a `GNUPGHOME` of its own and an agent whose `pinentry-program` execs `pinentry-atria`, and types into the dialog; and by hand `printf 'SETDESC text\nGETPIN\n' | pinentry-atria` speaks the protocol from a terminal in a session with a config running.

**Greeter.** A greeter config runs in a session whose fakes play `scenarios/greeter.toml` (greetd and logind alone; the session exports `GREETD_SOCK`). The greeter's users come from a passwd file of the test's own (`ATRIA_TEST_GREETD_PASSWD`), so a test never lists the machine's users.

## Benchmark

`just test bench` (`headless bench`) runs the end-to-end shell for numbers. Its runs, gates, tracked numbers and baseline are in [performance](performance.md#the-benchmark); a change that moves them commits a new baseline with it.

The dock config's `tests/configs/bench/example` is a symlink to `tests/e2e-shell`; a build that cannot follow `../` replaces it with a copy.
