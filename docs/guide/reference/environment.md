# Environment and files

The environment variables the shell reads and the files it keeps. A test checks that every `ATRIA_…` variable in the sources has a row here, the test hooks in their own section.

## `ATRIA_…` variables

An empty value counts as unset. A value that is not listed stops `atria` at its start, with a message naming the variable; the other commands (`atria msg`, `atria docs`) ignore it. A program that builds its own shell passes the choice to `ShellBuilder::renderer` and `input_method` instead.

| Variable | Read by | Means |
|---|---|---|
| `ATRIA_INPUT_METHOD` | the `atria` binary | Lets the `InputMethod` global bind `zwp_input_method_v2` to read and write the text fields of other applications. `touch` binds while the seat has a touch device, `always` binds whenever a window needs it; unset, it is off and `InputMethod.availability` is `not-configured`. Any other value is refused. `--input-method` overrides it ([command line](cli.md)). It also grants `InputMethod.press` and `release`, the keys through a virtual keyboard. Home-manager sets it with `programs.atria.inputMethod`. |
| `ATRIA_RENDERER` | the `atria` binary | `gpu` draws with the GPU (FemtoVG over EGL) and falls back to software when EGL fails. `software`, or unset, is Slint's software renderer ([why](../../decisions/0044-software-renderer-by-default.md)); any other value is refused. `--renderer` overrides it ([command line](cli.md)). `atria check` skips the `transform-not-drawn` and `backdrop-blur-not-drawn` lints when it is `gpu`, and runs `text-transform-uncached` only then. `atria report` reads it too. |
| `ATRIA_PINENTRY_FALLBACK` | `pinentry-atria` | The pinentry program to run when no shell shows requests; `--fallback` overrides it ([command line](cli.md)). |
| `ATRIA_XKB_CONFIG_ROOT` | the build, not the shell | The xkb directory (xkeyboard-config's `share/X11/xkb`) compiled in for the `Compositor` service's layout ids, looked in after `XKB_CONFIG_ROOT`; the Nix package sets it, since NixOS has no `/usr/share/X11/xkb`. |

## Other variables

| Variable | Used for |
|---|---|
| `RUST_LOG` | The log levels (named in `atria --help`), `info` by default; `RUST_LOG=atria=debug` prints a line per service event ([getting started](../getting-started.md)). |
| `SLINT_DEBUG_PERFORMANCE` | Slint's own switch for frame statistics, such as `refresh_lazy,console` ([troubleshooting](../troubleshooting.md)). |
| `TERMINAL` | The terminal that runs an application whose desktop entry has `Terminal=true`, as `$TERMINAL -e …`; without it the `xdg-terminal-exec` command when it is in `PATH`, else the first of foot, alacritty, kitty, ghostty, wezterm, konsole, gnome-terminal and xterm that is. |
| `WAYLAND_DISPLAY`, `XDG_RUNTIME_DIR` | The compositor's socket and the runtime directory, which holds the shell's [IPC socket](ipc.md#transport). |
| `XDG_CONFIG_HOME`, `HOME` | The config directory, `$XDG_CONFIG_HOME/atria`, or `~/.config/atria`. |
| `XDG_STATE_HOME` | The state directory below, `~/.local/state` where it is unset. |
| `XDG_DATA_HOME`, `XDG_DATA_DIRS`, `XDG_CURRENT_DESKTOP` | The `Applications` service: the desktop entries it reads and the `OnlyShowIn` and `NotShowIn` filter. |
| `LC_ALL`, `LC_MESSAGES`, `LANG` | The locale of application names and of polkit's messages: the first one set. |
| `XKB_CONFIG_ROOT` | The xkb directory whose `rules/evdev.xml` gives the `Compositor` service its layout ids, before the one compiled in and the usual paths. |
| `SWAYSOCK`, `HYPRLAND_INSTANCE_SIGNATURE`, `NIRI_SOCKET` | Where the `Sway`, `Hyprland` and `Niri` services find their compositor. |
| `DBUS_SESSION_BUS_ADDRESS`, `DBUS_SYSTEM_BUS_ADDRESS` | The buses, as every D-Bus program finds them. |
| `NOTIFY_SOCKET`, `JOURNAL_STREAM` | systemd's: the watchdog the shell arms while the session is locked, and logging to the journal instead of stderr. |

## Files

| File | Holds |
|---|---|
| `$XDG_CONFIG_HOME/atria/` | The config directory: `shell.slint`, and `settings.toml` beside it ([settings](settings.md)). |
| `$XDG_RUNTIME_DIR/atria/$WAYLAND_DISPLAY/ipc.sock` | The IPC socket, with `ipc.lock` beside it for the one shell per display. |
| `$XDG_STATE_HOME/atria/saved.json` | What the config keeps in the `Saved` global. |
| `$XDG_STATE_HOME/atria/applications.json`, `launches.json` | How often each application and each of a config's own launcher items was launched. |
| `$XDG_STATE_HOME/atria/notifications.json` | The notification server's settings: do not disturb, and the id the next notification gets. |
| `$XDG_STATE_HOME/atria/leases/` | The temporary overrides of a setting (a lease, such as a brightness held for a while), so a restarted shell resumes them. |
| `~/.local/share/atria/ui` | The `@atria` library, linked there by the home-manager module for editors ([editor setup](../editor-setup.md)). |

## Test hooks

The `ATRIA_TEST_…` variables, and `ATRIA_HYPRLAND`, `ATRIA_NIRI` and `ATRIA_LABWC`, are for the tests and the private headless session only: [testing](../../testing.md#test-hooks) lists them.
