# gnotria

> [!NOTE]
> gnotria is here to demonstrate atria: how close one config can come to a full desktop shell. Its look and behaviour follow GNOME Shell, the work of the GNOME developers. For the real desktop, see [GNOME](https://www.gnome.org).

An example of what one atria config can do, modelled on GNOME Shell 51 and running on sway: the top bar with Quick Settings and the date menu, the overview with the dash and the app grid, the switchers, banners and the OSD, the end-session, polkit and run dialogs, the lock screen, a screenshot UI and an on-screen keyboard.
It is one config directory written against the `@atria` library only, and `settings.toml` sets its style, commands and pins.

## What differs from GNOME

- **No blur.** A window can't read what is under it, so the lock screen and the overview show the wallpaper dimmed, not blurred.
- **Dark Style is the shell's own.** The Quick Settings tile flips the shell's palette and is kept across restarts; atria can't write the system's colour scheme. With `style = "auto"` the shell follows the desktop's scheme until the tile is used.
- **Night Light is a manual tint.** The tile applies `night-light` kelvin through the gamma service; there is no schedule or location.
- **No screen recording.** The screenshot UI takes stills only (no cast toggle, no pointer toggle), and its notification has no "Show in Files" button.
- **No drag and drop.** Windows can't be dragged to workspaces or the dash, and the dash can't be reordered or folders made.
- **Search finds applications only.** The overview has none of GNOME's search providers (Files, Settings, Calculator, Characters).
- **Quick Settings has no VPN or hotspot tile,** and the top bar has no accessibility menu.
- **No calendar events, weather or world clocks.** The date menu has the calendar, notifications and media.
- **Airplane Mode is approximate.** It switches Wi-Fi and Bluetooth off together; there is no rfkill switch to read.
- **Banners keep their own timer.** They expire after four seconds even while the pointer rests on one.
- **Previews are taken, not live.** Window pictures are refreshed at most every 500 ms, and only for the window under the pointer.
- **The on-screen keyboard** has the US layout and one symbols page: no suggestions, emoji page, accents under a held key or key repeat.
- **End-session dialogs** don't list open applications or other sessions, and there is no "install updates" choice.
- **Fonts and icons are not shipped.** GNOME's wallpapers, Adwaita Sans and its shell icons are not in the repository; missing icons leave their space empty.

## Dependencies

atria needs sway 1.11 or later. Each service says `not running` while its daemon is missing, and the shell carries on without that part.

- **Daemons:**
  - NetworkManager for Wi-Fi and the network menu;
  - BlueZ for Bluetooth;
  - UPower for the battery, and power-profiles-daemon for Power Mode;
  - PipeWire and WirePlumber for audio and the OSD;
  - polkit and a running polkitd for the authentication dialog;
  - a desktop portal that knows the colour scheme (`xdg-desktop-portal-gnome` or `-gtk`) for `style = "auto"`.
- **Fonts:** Adwaita Sans is recommended (`font = "Adwaita Sans"`); empty uses the system's sans.
- **Icons:** the Adwaita icon theme for the shell's symbolic icons, and an icon theme for applications (Papirus, for one) as `app-icon-theme`; empty uses `icon-theme`.
- **xdg-desktop-portal-wlr** for screen sharing.
- **For the keyboard in other applications:** start the shell with `ATRIA_INPUT_METHOD=touch` (or `always`); without it the keyboard types into the shell's own fields only.

## Install

With the home-manager module, point `programs.atria.configDir` at a copy of this directory.

Without it, copy the directory to `~/.config/atria` and start the shell from sway's config:

```sh
cp -r examples/gnotria ~/.config/atria
```

```
exec atria
```

`atria check --deny-warnings --config examples/gnotria` lints it. `atria msg reload` applies a change to the files.

## The sway snippet

The shell takes its bindings as handlers. On sway, `nop atria call NAME` reaches them without starting a process; `atria msg list` shows every handler and window.

```
# the overview, on its own Super (it fires after a Super chord too), and the app grid
bindsym --release Super_L  nop atria call toggle-overview
bindsym $mod+a             nop atria call toggle-app-grid
# switchers: applications, windows of one application, keyboard layouts
bindsym Mod1+Tab           nop atria call switcher-next
bindsym Mod1+Shift+Tab     nop atria call switcher-prev
bindsym Mod1+grave         nop atria call switcher-window-next
bindsym $mod+Tab           nop atria call switcher-show
bindsym --release Alt_L    nop atria call switcher-commit
bindsym $mod+space         nop atria call switch-layout
bindsym $mod+Shift+space   nop atria call switch-layout-previous
# dialogs and the session
bindsym Mod1+F2            nop atria call run-dialog
bindsym $mod+l             nop atria call lock
bindsym $mod+Shift+q       nop atria call session-dialog power-off
# screenshots and the keyboard
bindsym Print              nop atria call screenshot
bindsym $mod+k             nop atria call toggle-keyboard
# the OSD follows these
bindsym XF86AudioRaiseVolume  nop atria call volume-up
bindsym XF86AudioLowerVolume  nop atria call volume-down
bindsym XF86AudioMute         nop atria call volume-mute
bindsym XF86MonBrightnessUp   nop atria call brightness-up
bindsym XF86MonBrightnessDown nop atria call brightness-down
```

`session-dialog` takes `log-out`, `reboot` or `power-off`. The Alt+Tab switcher closes when Alt is let go, which sway reports to `switcher-commit`.

GNOME tiles without title bars or borders, with a gap:

```
default_border none
default_floating_border none
titlebar_padding 1
gaps inner 10
gaps outer 10
```

## Settings

`settings.toml` lists every setting with its default and a line on what it does; `settings.slint` declares them.

| Key | Sets |
|---|---|
| `style`, `accent` | dark, light or the desktop's scheme; one of GNOME's nine accents |
| `font`, `icon-theme`, `app-icon-theme` | the text font, the icon theme of the shell's symbolic icons and the one of application icons (empty: `icon-theme`) |
| `animations` | `false` turns every transition off |
| `night-light` | the colour temperature of Night Light, in kelvin |
| `clock-format`, `battery-percent` | the bar's clock pattern and the battery's percentage |
| `settings-command` | the command of the settings buttons; empty hides them |
| `power-countdown` | seconds the end-session dialogs count before they act |
| `hot-corner` | the area at the top left that opens the overview |
| `dock`, `pinned` | the dash in the overview only or always, and its pinned applications |
| `week-start` | the calendar's first day |
| `wallpaper` | an image for the overview's box and the lock screen; empty is the base colour |
| `screenshot-editor` | a program that opens each screenshot after it is saved |
| `[atria.lock.methods.<id>]` | the lock's authentication methods, a fingerprint reader beside the password |

## Media

The pictures are made by `cargo run -p atria-e2e --example media -- examples/gnotria OUT` from `media.toml`, in a private session with the system's fonts.

<p><img src="media/hero.png" width="100%" alt="The overview with the live window previews and the dash"></p>

## Showcase

The overview from its key with a search, the app grid from the dash, then Quick Settings with its Wi-Fi menu. [The full tour (MP4)](media/tour.mp4).

<p><img src="media/showcase.gif" width="100%" alt="The overview, the app grid and Quick Settings"></p>

## Pictures

<p><img src="media/quick-settings.png" width="49%" alt="Quick Settings"> <img src="media/wifi.png" width="49%" alt="Quick Settings, the Wi-Fi menu"></p>
<p>Quick Settings &middot; Quick Settings, the Wi-Fi menu</p>

<p><img src="media/bluetooth.png" width="49%" alt="Quick Settings, the Bluetooth menu"> <img src="media/power-mode.png" width="49%" alt="Quick Settings, power profiles"></p>
<p>Quick Settings, the Bluetooth menu &middot; Quick Settings, power profiles</p>

<p><img src="media/sound-output.png" width="49%" alt="Quick Settings, the sound output"> <img src="media/date-menu.png" width="49%" alt="The date menu with a notification and the media player"></p>
<p>Quick Settings, the sound output &middot; The date menu with a notification and the media player</p>

<p><img src="media/banner.png" width="49%" alt="A banner"> <img src="media/overview-search.png" width="49%" alt="The overview searching"></p>
<p>A banner &middot; The overview searching</p>

<p><img src="media/app-grid.png" width="49%" alt="The app grid"> <img src="media/switcher.png" width="49%" alt="Alt+Tab through the applications"></p>
<p>The app grid &middot; Alt+Tab through the applications</p>

<p><img src="media/run-dialog.png" width="49%" alt="The run dialog"> <img src="media/end-session.png" width="49%" alt="The end-session dialog"></p>
<p>The run dialog &middot; The end-session dialog</p>

<p><img src="media/polkit.png" width="49%" alt="The authentication dialog"> <img src="media/screenshot.png" width="49%" alt="The screenshot UI"></p>
<p>The authentication dialog &middot; The screenshot UI</p>

<p><img src="media/keyboard.png" width="49%" alt="The on-screen keyboard"> <img src="media/osd.png" width="49%" alt="The OSD on a volume change"></p>
<p>The on-screen keyboard &middot; The OSD on a volume change</p>

<p><img src="media/lock.png" width="49%" alt="The lock screen"></p>
<p>The lock screen</p>

