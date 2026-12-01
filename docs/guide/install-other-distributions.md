# Install on Arch Linux and Ubuntu

atria is a Nix flake first ([install and start atria](how-to/install.md)). This page installs it without Nix on **Arch Linux** and **Ubuntu 26.04 or later**: the packages, a release or a build, and the few files the Nix modules would write.

## What you need

- **sway 1.11 or later.** The platform needs the keyboard focus rules of sway 1.10 and the `ext-*` protocols of 1.11. **Ubuntu 24.04 is not supported:** its sway 1.9 takes the keyboard from a window that holds it on demand, so a typing field loses it as soon as it is clicked. Hyprland 0.54 or later and niri 25.08 or later work as an alpha and are not covered here ([compositors](compositors.md)).
- **Rust 1.99 or later** (`rust-version` in the root `Cargo.toml`). Arch's `rust` package has it. Ubuntu 26.04's `rustc` is older, so use `rustup` there; the checkout's `rust-toolchain.toml` pins 1.99.1, which rustup downloads on the first build.
- **A font and a time zone database.** Without a font, text draws nothing. Without `tzdata`, the calculator's prelude fails (`Calculator` has no units) and `Clock`'s zones are all UTC.

What a sway version lacks is not an error: a global whose protocol is missing has the `availability` `not-supported` ([compositors](compositors.md)). sway 1.11 lacks `ext-workspace-v1` and single-window capture, which sway 1.12 has.

## 1. Packages

**Arch Linux:**

```sh
sudo pacman -S --needed base-devel git clang pkgconf wayland libxkbcommon libglvnd fontconfig \
  libpipewire pam rust sway pipewire wireplumber pipewire-pulse ttf-dejavu tzdata xkeyboard-config \
  mesa adwaita-icon-theme
```

**Ubuntu 26.04 or later:**

```sh
sudo apt install build-essential git curl pkg-config libclang-dev libwayland-dev libxkbcommon-dev \
  libegl-dev libfontconfig-dev libpipewire-0.3-dev libpam0g-dev rustup sway pipewire wireplumber \
  pipewire-pulse fonts-dejavu-core tzdata xkb-data libgl1-mesa-dri adwaita-icon-theme
rustup default stable
```

The first line of each command is what the build needs (the development files of wayland, libxkbcommon, GL, fontconfig, PipeWire and PAM, `pkg-config`, libclang, `git` and `curl`), the second what runs. `libclang` is for the PipeWire bindings and is needed only to build. `mesa` and `libgl1-mesa-dri` are the GPU driver, needed only for `ATRIA_RENDERER=gpu`; the shell draws in software by default. The GL development files stay a build dependency. The icon theme is for `Icons`; an unknown icon takes a generic one. `pipewire-pulse` is for programs that speak PulseAudio.

A service whose daemon is missing says `not-running` and the shell carries on, so add what the config imports: `networkmanager` (Ubuntu `network-manager`) for `Network`, `bluez` for `Bluetooth`, `upower` and `power-profiles-daemon` for `Power`, `polkit` (`polkitd`) for `Polkit`, `fprintd` (Ubuntu also `libpam-fprintd`, which holds `pam_fprintd`) for a fingerprint that unlocks the lock ([the lock](#4-the-lock)). `Notifications` and `Tray` own their D-Bus names, so stop mako or dunst first.

## 2. Build and install

**From a release:** each [release](https://github.com/cyl3x/atria/releases) has a tarball of what this section installs, built for x86_64. It needs these packages in place of section 1's:

```sh
# Arch Linux
sudo pacman -S --needed wayland libxkbcommon libglvnd fontconfig libpipewire pam sway pipewire \
  wireplumber pipewire-pulse ttf-dejavu tzdata xkeyboard-config mesa adwaita-icon-theme
# Ubuntu 26.04 or later
sudo apt install sway pipewire wireplumber pipewire-pulse fonts-dejavu-core tzdata xkb-data \
  libwayland-egl1 libgl1-mesa-dri adwaita-icon-theme
```

Unpack it into `/usr/local`, then continue at `C=` below:

```sh
sha256sum -c atria-<version>-x86_64-linux.tar.gz.sha256
sudo tar -C /usr/local --strip-components=1 -xf atria-<version>-x86_64-linux.tar.gz
atria docs --library ~/.local/share/atria/ui
```

**From the source:**

```sh
git clone https://github.com/cyl3x/atria && cd atria
tools/vendor.sh refresh
cargo build --release --locked -p atria
```

**`tools/vendor.sh refresh` is not optional:** the workspace builds patched copies of Slint 1.19.0 and `femtovg` 0.28.0 from `vendor/`, which is generated from the upstream `.crate` files and the patch series in `vendor/patches/` and is not in the repository; without it cargo stops and names the command. It needs `git`, `curl` and a network, runs once per clone, and is silent when `vendor/` is current (run it again after a pull that changes `vendor/patches/` or `vendor/crates.toml`). `--locked` matters: the build uses the checkout's own `Cargo.lock`. A first release build takes a quarter of an hour on four cores and 10 to 20 GB of disk in `target/`.

**For a distribution's package:** atria builds its own patched Slint and femtovg from `vendor/`, so a distribution's Slint package cannot be used. An offline build downloads the `.crate` files that `vendor/crates.toml` pins (it lists each one's version and sha256) before the build, then runs `tools/vendor.sh refresh --from <dir with the .crate files> --out vendor` in place of the plain `refresh`; `cargo fetch --locked` or a vendored registry supplies the rest.

Install what the build made. The lock finds its helper **beside** `atria`, so the three binaries stay together:

```sh
sudo install -Dm755 target/release/atria target/release/atria-lock-auth target/release/pinentry-atria -t /usr/local/bin
sudo install -d /usr/local/share/atria
sudo cp -R examples /usr/local/share/atria/examples
sudo cp -R contrib /usr/local/share/atria/contrib
sed 's|/usr/bin/|/usr/local/bin/|' contrib/systemd/atria.service | sudo install -Dm644 /dev/stdin /usr/local/lib/systemd/user/atria.service
target/release/atria docs --library ~/.local/share/atria/ui
```

The `sed` points the unit, which runs `/usr/bin/atria`, at `/usr/local/bin`; the last line writes the library's files for an editor ([editor setup](editor-setup.md)). Every file of [`contrib/`](../../contrib) has a header that says where it goes; the rest of this page reads them from the copy above:

```sh
C=/usr/local/share/atria/contrib
```

[`contrib/arch/PKGBUILD`](../../contrib/arch/PKGBUILD) builds a package of the same layout for Arch, with the dependencies of section 1 and the PAM file in `/etc/pam.d`.

## 3. A config

```sh
cp -R /usr/local/share/atria/examples/gnotria ~/.config/atria
atria check --config ~/.config/atria
```

`check` compiles the config without running it and prints the lints ([lints](lints.md)). The example shell is a whole shell with a bar, panels and a launcher; start from [getting started](getting-started.md#1-write-a-first-bar) to write your own.

## 4. The lock

The lock checks what is typed against a PAM service named `atria-lock`. Without that file the `Lock` global says `not-configured` and never locks, the safe state.

```sh
sudo install -Dm644 $C/pam/atria-lock /etc/pam.d/atria-lock
```

The file is self-contained on purpose:

```
auth     sufficient  pam_unix.so
auth     required    pam_deny.so
account  required    pam_permit.so
```

**Do not `include` `common-auth` (Ubuntu) or `system-auth` (Arch).** They carry what the distribution adds to every login, and the lock must accept only what its methods accept:

- Ubuntu's `common-auth` is generated from every enabled PAM profile. With `libpam-fprintd` installed, its profile puts `pam_fprintd` before `pam_unix`: the check then waits up to ten seconds for a finger, and a match ends the stack with no password. A touch or a token must not unlock a screen unless it is a lock method of its own.
- Arch's `system-auth` has `pam_faillock` around `pam_unix`, and anything an administrator adds to it reaches the lock.

The trade-off: `pam_unix` reads `/etc/shadow` only. A user from systemd-homed, LDAP or SSSD needs that module's line in place of `pam_unix` (`pam_systemd_home.so`, `pam_sss.so`). Check it as yourself, with a wrong, the right and an empty password (the helper reads one line from stdin; exit 0 is a match):

```sh
printf 'wrong\n' | atria-lock-auth --method atria-lock; echo $?
```

**A finger, a key or a camera that unlocks** is a passive method: a second PAM service that runs while the session is locked, beside the password, and whose success unlocks. Install its file and declare it in `settings.toml`:

```sh
sudo install -Dm644 $C/pam/atria-lock-fingerprint /etc/pam.d/atria-lock-fingerprint
```

```toml
# settings.toml
[atria.lock.methods.password]

[atria.lock.methods.fingerprint]
passive = true
```

`contrib/pam` has the fingerprint, security key (`pam_u2f`) and program (`pam_exec`) stacks. A passive stack asks for no typed text and holds no `pam_faillock`: a method whose stack contains it is unavailable and never started. A config shows the methods through `Lock.methods` ([a lock screen](how-to/lock-screen.md)).

## 5. Run it

The shell runs as a systemd user service in the graphical session. The unit ([`contrib/systemd/atria.service`](../../contrib/systemd/atria.service)) restarts after 100 ms and backs off to 10 s, and never gives up: a crash must not leave a locked screen red for good. The Nix module writes the same directives.

sway's package imports `WAYLAND_DISPLAY` and `SWAYSOCK` into the user manager (`/etc/sway/config.d/50-systemd-user.conf`) but starts no target, and `graphical-session.target` refuses a manual start. Give sway a target that binds it, and start that from sway's config:

```sh
install -Dm644 $C/systemd/sway-session.target ~/.config/systemd/user/sway-session.target
echo 'exec systemctl --user start sway-session.target' >> ~/.config/sway/config
systemctl --user daemon-reload
systemctl --user enable atria
```

Log out and in (or `swaymsg reload`, then `systemctl --user start sway-session.target`), and make sure no other bar runs: sway's default config has a `bar { }` block. The unit passes `--hot`, so a save of the config reloads it; drop `--hot` from the unit for a config you do not edit. `atria msg reload` or `systemctl --user reload atria` reloads by hand, and `journalctl --user -u atria` is the log.

Without systemd's help, `exec atria` in sway's config starts the shell too, but nothing restarts it.

## 6. Optional parts

Each file starts with a comment that says where it goes.

**Game controllers** (`Pad`, the controller wheel). The rule gives the seat's active user read access to controllers.

```sh
sudo install -Dm644 $C/udev/70-atria-pad.rules /usr/lib/udev/rules.d/70-atria-pad.rules
sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=input
```

**Notifications sent before the shell runs.** A notification sent at login or while the shell restarts is lost, or it starts another installed notification daemon (mako, dunst, swaync), which then keeps the name for the session. An activation file makes the bus start `atria.service` for it, and the shell takes the notification once it owns the name. Install it only for a user whose config places `NotificationServer`: without it every notification waits out the bus's activation timeout (25 s) and is lost.

```sh
install -Dm644 $C/dbus/org.freedesktop.Notifications.service ~/.local/share/dbus-1/services/org.freedesktop.Notifications.service
```

**gpg-agent's pinentry.** gpg asks the running shell (`Pinentry`, [`examples/features/pinentry/pinentry.slint`](../../examples/features/pinentry/pinentry.slint)) for a passphrase, and falls back to `pinentry-curses` when no shell shows requests. `gpg-agent.conf` takes a path and no arguments, hence the wrapper. Install `pinentry-curses` (Ubuntu) or `pinentry` (Arch) for the fallback.

```sh
sudo install -Dm755 $C/gnupg/pinentry-atria-fallback /usr/local/bin/pinentry-atria-fallback
cat $C/gnupg/gpg-agent.conf >> ~/.gnupg/gpg-agent.conf
gpgconf --kill gpg-agent
```

**Screen-share chooser.** With `xdg-desktop-portal-wlr` (Ubuntu and Arch have it) the shell's `screencast-chooser` handler ([`examples/features/chooser/chooser.slint`](../../examples/features/chooser/chooser.slint)) picks the output or window; with no shell running the share is declined.

```sh
install -Dm644 $C/xdg-desktop-portal-wlr/config ~/.config/xdg-desktop-portal-wlr/config
systemctl --user restart xdg-desktop-portal-wlr
```

**A login screen** (`Greetd`, the example greeter). greetd starts sway with the greeter's config as its session. A runtime that fails hands the console to greetd's text greeter, `agreety` (it must be on the greeter's `PATH`: `/usr/bin` on Arch, `/usr/sbin` on Ubuntu), but keep another TTY open while you try it. The greeter user is `greeter` on Arch and `_greetd` on Ubuntu; its remembered choice lives in a state directory because it has no home.

```sh
sudo apt install greetd              # Arch: sudo pacman -S greetd
sudo install -Dm755 $C/greeter/atria-greeter $C/greeter/atria-greeter-in-compositor /usr/local/bin/
sudo install -Dm644 $C/greeter/sway.conf /etc/atria-greeter/sway.conf
sudo install -d -o greeter -g greeter /var/lib/atria-greeter     # Ubuntu: _greetd
sudoedit /etc/greetd/config.toml     # [default_session]: see $C/greeter/greetd-config.toml
sudo systemctl enable greetd         # replaces your display manager
```

Set the keyboard layout the password is typed in, and the outputs' scale, in `/etc/atria-greeter/sway.conf` (the comments show how). The greeter reads the example in `/usr/local/share/atria/examples/greeter`, a directory of plain files; to change it, copy it with `cp -R` and edit the copy. [Previewing](previewing.md#a-greeter) shows it without greetd.

## When it does not work

- **`atria check` fails or the bar is missing:** [troubleshooting](troubleshooting.md).
- **The lock is `not-configured`:** the PAM file of section 4 is missing, or the helper is not beside `atria`.
- **Text draws nothing:** no font (`fc-match` prints one if there is).
- **`Calculator` has no units, or `Clock` says UTC:** no `tzdata`.
- **The unit does not start:** `systemctl --user status atria` says `ConditionEnvironment` when `WAYLAND_DISPLAY` is not in the user manager's environment (`systemctl --user show-environment`), and a unit that is `inactive` waits for `sway-session.target`.
- **A global is `not-supported`:** the compositor lacks its protocol ([above](#what-you-need)).
