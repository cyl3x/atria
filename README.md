# atria

A desktop shell framework for Wayland. A whole desktop (bar, panels, launcher, notifications, lock screen, greeter) is one config written in [Slint](https://slint.dev). atria backs it with services for audio, Bluetooth, network, power, media players, notifications, the tray, applications, the clipboard, polkit, pinentry, the lock screen and greetd, and your own in Rust or as a script.

- **You pay for what you use:** a capability the config doesn't use costs nothing, and one it uses does its costly work, such as a CPU graph or a window preview, only while it is on screen. Nothing polls where the system reports changes.
- **Idle is free:** 0 wakeups and 0 ms CPU while nothing happens. The benchmark's test shell starts in 98 ms, takes 77 MB and opens its windows in under 8 ms ([performance](docs/performance.md#the-baseline)).
- **No crash, no freeze:** when one capability fails, such as Bluetooth when its daemon stops, the rest of the desktop runs on, and a mistake in the config never takes the shell down.

<p><a href="docs/media/tour.mp4"><img src="docs/media/tour.gif" width="100%" alt="A terminal starts the example shells cytria, gnotria and noctria in turn"></a></p>

## Quick start

A config is a directory with a `shell.slint`, by default `~/.config/atria`. A bar with the time:

```slint
import { ExclusiveZone, LayerWindow } from "@atria/lib.slint";
import { Clock } from "@atria/clock.slint";
import { Palette } from "std-widgets.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    per-output: true;
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: Palette.background;

    HorizontalLayout {
        padding: 9pt;
        Text { text: Clock.format(Clock.now, "%H:%M"); }
    }
}
```

`atria --hot` starts it and replaces the windows on every save; a save that doesn't compile leaves the running version. `atria check` compiles and lints a config without a display. [Getting started](docs/guide/getting-started.md) continues from here.

## Compatibility

- **sway** 1.11 or later.
- **Hyprland** 0.54 or later, as an alpha.
- **Any other compositor with `wlr-layer-shell`.** `Compositor` gets workspaces and windows from `ext-workspace-v1` and `ext-foreign-toplevel-list-v1` where it has them, and each other protocol enables its capability, such as `ext-session-lock-v1` for the lock screen ([the protocols](docs/development/wayland-platform.md#compositor-requirements)).

[Compositors](docs/guide/compositors.md) says what each backend adds.

## Install

atria is a Nix flake with home-manager and NixOS modules:

```nix
inputs.atria = {
  url = "github:cyl3x/atria";
  inputs.nixpkgs.follows = "nixpkgs"; # one nixpkgs: atria shares the system's libraries and font cache
};

# home-manager
imports = [ inputs.atria.homeModules.default ];
programs.atria.enable = true;
```

See [install and start atria](docs/guide/how-to/install.md), or [Arch Linux and Ubuntu](docs/guide/install-other-distributions.md) for a release tarball or a build from source.

## Examples

| | |
|---|---|
| [cytria](examples/cytria/) | a bar of islands with dropdowns, a tool disc and a controller wheel |
| [gnotria](examples/gnotria/) | modelled on GNOME Shell: Quick Settings, the overview, an on-screen keyboard |
| [noctria](examples/noctria/) | modelled on Noctalia: a capsule bar, a control center, ten palettes |
| [greeter](examples/greeter/) | a login screen for greetd |
| [custom-service](examples/custom-service/) | a service of your own in Rust |
| [features](examples/features/) | one small config per feature, each its test's config |

## Documentation

[docs/](docs/README.md) has the guide (a tutorial, how-tos and the generated reference) and the pages for working on atria.

## Status

atria is 0.1. Until 1.0, the config-facing interface (the `@atria` library, IPC and the CLI, `settings.toml`, lint names, the Nix modules) breaks without a deprecation period; the Rust crates stay unstable ([ADR 0006](docs/decisions/0006-public-interface-promise.md)).

## AI use

atria is developed with the support of [Claude](https://claude.com). Every change passes clippy and the full test base: unit and property tests, end-to-end tests that run real configs in a headless sway session, NixOS VM tests for the lock, the greeter and polkit, and the benchmark's gates on idle cost and memory.

## Acknowledgements

atria learned from these projects. Thank you to their authors and contributors:

- [Quickshell](https://quickshell.org): a shell runtime that loads a config, services that live with the process, and the PipeWire volume and tray rules.
- [wayle](https://github.com/wayle-rs/wayle): one crate per service, snapshot properties and the lint posture.
- [ironbar](https://github.com/JakeStanger/ironbar): the command line that drives the shell over its IPC.
- [Spell](https://github.com/VimYoung/Spell): the shape of a Slint platform on smithay-client-toolkit with layer-shell surfaces.
- [Astal](https://aylur.github.io/astal/): a library of per-area services for shell configs.
- [Noctalia](https://github.com/noctalia-dev/noctalia): the lock screen's pitfalls and a complete shell's feature list; noctria follows its look.
- [GNOME Shell](https://gitlab.gnome.org/GNOME/gnome-shell): gnotria follows its look and behaviour.
- [KDE Plasma](https://kde.org/plasma-desktop/): the tray's menu for items without a dbusmenu.
- [Waybar](https://github.com/Alexays/Waybar): the reference for sway IPC, the tray, the battery, the network and several outputs.
- [walker](https://github.com/abenz1267/walker): the launcher's match tiers and fuzzy ranking, and a scope per launched application.
- [SwayNotificationCenter](https://github.com/ErikReider/SwayNotificationCenter): a popup times out, the notification stays.
- [SwayOSD](https://github.com/ErikReider/SwayOSD): the on-screen display for volume, brightness and lock keys.
- [ReGreet](https://github.com/rharish101/ReGreet): the greeter's greetd conversation, session list and power actions.
- [squeekboard](https://gitlab.gnome.org/World/Phosh/squeekboard) and [wvkbd](https://github.com/jjsullivan5196/wvkbd): the on-screen keyboard's protocols and its sticky modifiers.
- [python-dbusmock](https://github.com/martinpitt/python-dbusmock): the model for the test kit's fake D-Bus services.

atria is built on [Slint](https://slint.dev), [smithay-client-toolkit](https://github.com/Smithay/client-toolkit), [FemtoVG](https://github.com/femtovg/femtovg), [zbus](https://github.com/z-galaxy/zbus), [tokio](https://tokio.rs), [pipewire-rs](https://gitlab.freedesktop.org/pipewire/pipewire-rs), [nucleo](https://github.com/helix-editor/nucleo) and [nonstick](https://code.pfish.zone/crates/nonstick/).

## License

[GPL-3.0-or-later](LICENSE).
