# cytria

A full shell for sway: a bar of islands with dropdowns, a launcher, a window switcher, notifications, an OSD, a lock screen, the dialogs of the system's agents, a tool disc, a controller wheel and a drawing overlay. It is one config directory, and `settings.toml` sets its colours, commands and rules.


<img src="media/hero.png" alt="The desktop with the media dropdown open" width="100%">

## Showcase

The media and audio dropdowns opened from the bar, the launcher from its key, and the tool disc. [The full tour (MP4)](media/tour.mp4).

<img src="media/showcase.gif" alt="The media and audio dropdowns, the launcher and the tool disc" width="100%">

## Gallery

<p><img src="media/calendar.png" alt="The calendar" width="49%"> <img src="media/system.png" alt="The system dropdown" width="49%"><br><sub>The calendar · The system dropdown</sub></p>

<p><img src="media/display.png" alt="The display dropdown" width="49%"> <img src="media/audio.png" alt="The audio dropdown" width="49%"><br><sub>The display dropdown · The audio dropdown</sub></p>

<p><img src="media/battery.png" alt="The battery dropdown" width="49%"> <img src="media/bluetooth.png" alt="The Bluetooth dropdown" width="49%"><br><sub>The battery dropdown · The Bluetooth dropdown</sub></p>

<p><img src="media/network.png" alt="The network dropdown" width="49%"> <img src="media/notifications.png" alt="The notifications dropdown" width="49%"><br><sub>The network dropdown · The notifications dropdown</sub></p>

<p><img src="media/launcher.png" alt="The launcher" width="49%"> <img src="media/calculator.png" alt="The calculator" width="49%"><br><sub>The launcher · The calculator</sub></p>

<p><img src="media/switcher.png" alt="The window switcher" width="49%"> <img src="media/windows.png" alt="The window select" width="49%"><br><sub>The window switcher · The window select</sub></p>

<p><img src="media/power.png" alt="The power menu" width="49%"> <img src="media/bluetooth-menu.png" alt="The Bluetooth menu" width="49%"><br><sub>The power menu · The Bluetooth menu</sub></p>

<p><img src="media/osd.png" alt="The level edge on a volume change" width="49%"> <img src="media/banner.png" alt="A notification banner" width="49%"><br><sub>The level edge on a volume change · A notification banner</sub></p>

<p><img src="media/tools.png" alt="The tool disc" width="49%"> <img src="media/wheel.png" alt="The controller wheel" width="49%"><br><sub>The tool disc · The controller wheel</sub></p>

<p><img src="media/screenshot.png" alt="The screenshot tool" width="49%"> <img src="media/chooser.png" alt="The screen-share chooser" width="49%"><br><sub>The screenshot tool · The screen-share chooser</sub></p>

<p><img src="media/polkit.png" alt="The authentication dialog" width="49%"> <img src="media/pinentry.png" alt="The passphrase dialog" width="49%"><br><sub>The authentication dialog · The passphrase dialog</sub></p>

<p><img src="media/keyboard.png" alt="The on-screen keyboard" width="49%"> <img src="media/lock.png" alt="The lock screen" width="49%"><br><sub>The on-screen keyboard · The lock screen</sub></p>

The pictures are made by `cargo run -p atria-e2e --example media -- examples/cytria OUT` from `media.toml`, in a private session with the system's fonts.

## Dependencies

atria needs sway 1.11 or later ([install](../../docs/guide/install-other-distributions.md)). Each service says `not-running` while its daemon is missing, and the shell carries on without that part.

- **Daemons:**
  - NetworkManager for the network dropdown;
  - BlueZ for the Bluetooth dropdown and menu;
  - UPower for the battery, and power-profiles-daemon for its profiles, if you use them;
  - PipeWire and WirePlumber for audio and the OSD;
  - polkit and a running polkitd for the authentication dialog.
- **Fonts:** the glyph fonts are named in `settings.toml` and must be installed: a Nerd Font (`CaskaydiaCove Nerd Font`) and Font Awesome 7 Free and Brands. The text fonts are the system's `monospace` and `sans-serif`.
- **Optional tools,** by the setting that runs them (an empty command hides its button):

  | Setting | Default | For |
  |---|---|---|
  | `commands.pavucontrol` | `pavucontrol` | the audio dropdown's mixer |
  | `commands.blueman` | `blueman-manager` | the Bluetooth dropdown's manager |
  | `commands.nm-editor` | `nm-connection-editor` | the network dropdown's connections |
  | `commands.btop` | `foot -e btop` | the system dropdown's monitor |
  | `commands.displays` | `nwg-displays` | the display dropdown's output tool |
  | `commands.screenshot-editor` | empty | opens a screenshot: `satty --filename "$1"` or `swappy -f "$1"`; empty saves it to the XDG pictures directory (`screenshot-dir` overrides it) and copies it |
  | `commands.launcher-search` | empty | a program behind the launcher's `:` clipboard view (its line protocol is in `windows/launcher.slint`) |
  | `wheel` slice `terminal` | `foot` | the wheel's terminal |
  | `[[toolbar]]` examples | commented | colour picker `hyprpicker`, OCR `grim` `slurp` `tesseract` `wl-copy`, recorder `wf-recorder` |

- **xdg-desktop-portal-wlr** for the screen-share chooser: set `chooser_cmd=atria msg call screencast-chooser` in its config.
- **A game controller** for the wheel and desktop mode. Without one they do nothing.
- **`pinentry-atria`** for the passphrase dialog: point `pinentry-program` in `gpg-agent.conf` at it.

## Install

With the home-manager module, point `programs.atria.configDir` at a copy of this directory.

Without it, copy the directory to `~/.config/atria` and start the shell from sway's config:

```sh
cp -r examples/cytria ~/.config/atria
```

```
exec atria
```

The shell is made for tiled windows with a gap between them and the bezel and islands, which its rounded corners follow (`Style.radius`, 8 px), and a thin border:

```
gaps inner 8
gaps outer 8
default_border pixel 2
```

`atria check --deny-warnings --config examples/cytria` lints it. `atria msg reload` applies a change to the files.

## Key bindings

The shell takes its bindings as handlers. On sway, `nop atria call NAME` reaches them without starting a process:

```
bindsym $mod+space      nop atria call menu-toggle launcher
bindsym $mod+c          nop atria call menu-toggle calculator
bindsym $mod+Shift+e    nop atria call menu-toggle power
bindsym $mod+b          nop atria call menu-toggle bluetooth
bindsym $mod+Tab        nop atria call switcher-show
bindsym Mod1+Tab        nop atria call switcher-next
bindsym Mod1+Shift+Tab  nop atria call switcher-prev
bindsym $mod+n          nop atria call panel-toggle notifications
bindsym $mod+k          nop atria call toggle-keyboard
bindsym $mod+t          nop atria call toolbar-toggle
bindsym Print           nop atria call screenshot region
bindsym Shift+Print     nop atria call screenshot tools
bindsym $mod+d          nop atria call drawing toggle
bindsym XF86AudioRaiseVolume  nop atria call volume-up
bindsym XF86AudioLowerVolume  nop atria call volume-down
bindsym XF86AudioMute         nop atria call volume-mute
bindsym XF86AudioMicMute      nop atria call mic-mute
bindsym XF86MonBrightnessUp   nop atria call brightness-up
bindsym XF86MonBrightnessDown nop atria call brightness-down
```

Another compositor binds the same calls to `atria msg call NAME [ARG...]` run as a command. `atria msg list` shows every handler and window, and `panel-toggle` takes `calendar`, `media`, `system`, `display`, `audio`, `battery`, `bluetooth`, `network` or `notifications`. Alt+Tab held through `switcher-next` focuses the window when Alt is let go.

On a compositor that is not sway the scratchpad and binding-mode modules go: `bar/compositor.slint` is the one file that uses `Sway`, and a replacement that exports the same names (`ScratchpadSlot`, `ModeSlot`, `LeftDrawer`, `LeftDrawerLink`) is the whole port.

## Drawing

`atria msg call drawing toggle` draws on the screen: the left button with the tool, the middle button erases, the right button opens a picker of colours and tools (hold, move and let go, or click its middle and then a tool or colour), and the wheel sets the size, with Ctrl the opacity and with Shift the roundness. Escape drops what is being drawn, and ends drawing when there is none. Ctrl+Z undoes, Ctrl+Shift+Z or Ctrl+Y redoes, Ctrl+A selects all, Delete or Backspace deletes the selection, F fills the shapes, W switches the board, and Space freezes the screen under the drawing.

`drawing` also takes `activate`, `deactivate`, `clear`, `clear-and-deactivate`, `board-show`, `board-hide`, `board-toggle`, `board-clear`, `annotations-show`, `annotations-hide` and `annotations-toggle`, and `is-active` and `is-text-editing` print `true` or `false`. A freeze keeps a picture of the output (4 bytes a pixel) until it is lifted.

## Settings

`settings.toml` lists every setting with its default and a line on what it does: the theme and palette, the glyph and text fonts, the window icon rules, the commands, the temperature sensor, custom bar modules, the controller's wheel and desktop mode, and the lock screen's methods (`[atria.lock.methods.<id>]`, for a fingerprint reader beside the password). `settings.slint` declares them.

| Table or key | Sets |
|---|---|
| `[theme]`, `[palette]` | the colours, the mono font, the sizes and the animation duration |
| `glyph-font`, `solid-font`, `brands-font` | the fonts of the icons |
| `class-patterns`, `class-icons`, `title-patterns`, `title-icons`, `window-icon-default` | the glyph of a window by application id, then title |
| `custom-modules` | bar modules whose value is a command's output |
| `[commands]` | what the buttons run |
| `[[wheel]]`, `[desktop.*]` | the controller wheel's slices and desktop mode's buttons |
| `[[toolbar]]` | the tool disc: a spoke per table, each with its tools |
| `[draw]`, `[atria.sketch]` | the drawing overlay ([above](#drawing)) and the pen's options |
| `[keys]` | the bindings the tooltips mention |
| `temperature-sensor`, `temperature-label`, `temperature-critical` | the system dropdown's temperature gauge |
| `keyboard-layout` | the on-screen keyboard's letters, `us` or `de` |
| `reduce-motion` | no animation |
