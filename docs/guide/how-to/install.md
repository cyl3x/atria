# Install and start atria

atria installed, and started by your session: a systemd user service with home-manager, a line in the compositor's config without it. A first config to write is in [getting started](../getting-started.md).

atria is a Nix flake, `github:cyl3x/atria`, for nixpkgs 26.05 or newer. The home-manager module runs the shell as a systemd user service in the graphical session; its options are in [home-manager-options.md](../reference/home-manager-options.md).

The package is built on NixOS 26.05 (`packages.<system>.atria-unwrapped`) and relinked to the libraries of your nixpkgs (`packages.<system>.atria`); a binary runs only on the glibc it was built with or a newer one. The build is in a binary cache; without it, every update compiles atria and Slint:

```nix
# the NixOS config; elsewhere, the same two settings in nix.conf
nix.settings = {
  extra-substituters = [ "https://atria.cachix.org" ];
  extra-trusted-public-keys = [ "atria.cachix.org-1:74vNp0CqzxRMPy/WrhTydjvSu1d5liFNfgFtTFh89PU=" ];
};
```

```nix
# flake.nix
inputs.atria.url = "github:cyl3x/atria";
```

The modules relink with your system's packages. To install `packages.<system>.atria` without them, add `inputs.atria.inputs.nixpkgs.follows = "nixpkgs";`, so it takes your libraries too: with another fontconfig, atria can't use the system font cache and rescans every font on its first start. Never let `nixpkgs-baseline` follow yours, or the cache misses.

```nix
{ inputs, ... }:
{
  imports = [ inputs.atria.homeModules.default ];

  programs.atria.enable = true;
}
```

Switch, then log in again or start the service:

```sh
systemctl --user start atria
systemctl --user status atria
```

With only `enable`, the config directory is yours: edit `~/.config/atria` in place and the service reloads on every save. The log of the service:

```sh
journalctl --user -u atria -f
```

## Adapting it

- **To let Nix own the config,** set `configDir = ./shell;` to a directory with a `shell.slint`. The module checks it at build time, so a broken config fails the switch and not the next login.
- **To write `settings.toml` from Nix,** set `settings`; it becomes [`settings.toml`](../reference/settings.md).
- **To install for every user,** use the NixOS module (`programs.atria.enable = true;`). It has options for the game controllers (`pad`) and a login screen (`greeter`) ([nixos-options.md](../reference/nixos-options.md)). The shell itself runs per user, through the home-manager module.
- **Without home-manager,** start the shell from sway's config. `--hot` reloads on every save while you edit:

  ```
  # ~/.config/sway/config
  exec atria --hot
  ```

- **To get debug output from the service,** run `systemctl --user edit atria` and add `Environment=RUST_LOG=atria=debug`. Started by hand, the shell logs to stderr.
- **Without Nix,** [install on Arch Linux and Ubuntu](../install-other-distributions.md): the packages, the build, the user unit, the lock's PAM service and the optional parts.

## Traps

- **Remove sway's `bar { }` block.** The default config has one, and swaybar and the atria bar would stack.
- **The unit starts with `graphical-session.target`.** A sway that home-manager does not manage, or one with `wayland.windowManager.sway.systemd.enable = false`, never reaches it, and the service never starts. Start the shell from sway's config instead (`exec atria --hot`, above).

Reference: [home-manager options](../reference/home-manager-options.md), [NixOS options](../reference/nixos-options.md), [environment](../reference/environment.md).
