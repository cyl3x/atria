# noctria

> [!NOTE]
> noctria is here to demonstrate atria, nothing more. The Noctalia developers did an amazing job with their shell. This example is not meant as a rip-off, nor as a claim that atria does anything better. If you like how it looks, use the real thing: [Noctalia](https://github.com/noctalia-dev/noctalia).

An example of what one atria config can do, modelled on the look and behaviour of Noctalia 5.6.0. It is written against the `@atria` library only, for sway: a floating bar of capsules, a control center, a launcher, the session menu, notifications, an OSD, a wallpaper, a lock screen, a dock, a window switcher, the dialogs of the system's agents and a settings window.
Its look follows the Noctalia shell (MIT, Copyright (c) 2026 noctalia-dev); its icons are Tabler Icons (MIT, Copyright (c) 2020-2026 Paweł Kuna). The Noctalia logo and artwork are not used.

![The control center's Home tab over the desktop](media/hero.png)

## Showcase

The dock from the screen's edge, the launcher, the control center, then three palettes cross-fading in the settings window. [The full tour (MP4)](media/tour.mp4).

![The dock, the launcher, the control center and three palettes cross-fading in the settings window](media/showcase.gif)

## Gallery

<table>
<tr>
<td width="50%"><img src="media/launcher.png" width="100%"><br>The launcher, all applications as a grid</td>
<td width="50%"><img src="media/cc-audio.png" width="100%"><br>Control center: Audio</td>
</tr>
<tr>
<td><img src="media/cc-network.png" width="100%"><br>Control center: Network</td>
<td><img src="media/cc-bluetooth.png" width="100%"><br>Control center: Bluetooth</td>
</tr>
<tr>
<td><img src="media/cc-calendar.png" width="100%"><br>Control center: Calendar</td>
<td><img src="media/cc-notifications.png" width="100%"><br>Control center: Notifications, with two toasts</td>
</tr>
<tr>
<td><img src="media/clipboard.png" width="100%"><br>The clipboard history</td>
<td><img src="media/session.png" width="100%"><br>The session menu</td>
</tr>
<tr>
<td><img src="media/wallpapers.png" width="100%"><br>The wallpaper selector</td>
<td><img src="media/settings.png" width="100%"><br>The settings window</td>
</tr>
<tr>
<td><img src="media/tray-menu.png" width="100%"><br>A tray item's menu</td>
<td><img src="media/switcher.png" width="100%"><br>The window switcher</td>
</tr>
<tr>
<td><img src="media/dock.png" width="100%"><br>The dock</td>
<td><img src="media/osd.png" width="100%"><br>The volume OSD</td>
</tr>
<tr>
<td><img src="media/toast.png" width="100%"><br>A notification with actions</td>
<td><img src="media/lock.png" width="100%"><br>The lock screen</td>
</tr>
</table>

## What it has

- **Theme:** the ten built-in palettes in dark and light (`palette`, `mode`, `pure-black`), cross-faded in 400 ms; radii, spacing, type sizes and motion from Noctalia's tokens, scaled by `scale`, `font-scale`, `radius-scale` and `animation-speed`.
- **Bar:** a floating pill at the top or the bottom, capsules at 0.76 of its height, workspace pills, the default widget set, the tray with its menus and drawer, auto-hide. On a narrow output the bar drops widgets in a set order, the media title first (the order is in `bar.slint`).
- **Toasts and OSD:** 360 px notification cards with actions, and the OSD for volume, microphone, brightness, keyboard layout and Caps Lock.
- **Panels:** `panel.slint` documents the window every panel inherits, attached to the bar or floating.
- **Control center:** a compact or full sidebar (`cc-sidebar`) and the tabs Home (user card, media, date and time, six shortcut tiles from `cc-shortcuts`), Media, Audio, Monitor, Power, Network, Bluetooth, Calendar and Notifications (grouped, with clear). `atria msg call toggle-control-center <tab>` opens it at a tab. The Night Light tile tints the outputs at `night-temperature`.
- **Launcher:** the full and the simple layout, the views Recent, Pinned, All, Categories and Providers, a list or a grid, and the providers `=` and `/calc`, `/emo`, `/pan`, `/session` and `/win`. `atria msg call dmenu "$(printf 'one\ntwo')"` shows the lines as a choice and prints the picked one.
- **Clipboard, session and wallpaper selector:** the clipboard history with search, preview, pin and delete; the session menu as a row or a grid with a countdown ring for logout, reboot and shutdown; the selector, whose choice is kept in `Saved.wallpaper`.
- **Wallpaper:** a window on the background layer of every output that shows the picked picture, else the first of the wallpaper folder, else the surface colour; `wallpaper-fill` crops, fits or stretches it, a new picture cross-fades in `wallpaper-transition-ms`, and `wallpaper-rotate-seconds` goes through the folder.
- **Lock screen:** the wallpaper tinted with the surface colour, the time and the date, and a login box at the bottom with the user, what plays, the password field, chips for Caps Lock and the keyboard layout, PAM's notices and the passive methods of `[atria.lock.methods.<id>]`. A wrong password shakes the box. `idle-lock-seconds` locks after that long without input.
- **Dock:** off by default (`dock = true`). A capsule at the bottom or the top with the pinned and the running applications, icons that grow towards the pointer, a dot under a running one, and auto-hide.
- **Window switcher:** a carousel of five cards or a grid of icon tiles (`switcher-style`), with the window's picture where the compositor gives one.
- **Dialogs:** polkit's authentication prompt and Bluetooth's pairing questions as cards over everything; Wi-Fi passwords are asked in the Network tab.
- **Settings window:** palette, mode, pure black, corner radius, text size and animation speed; the bar's position, auto-hide and capsules; the wallpaper's folder, fill and transition; the control center's sidebar; the dock. A change applies at once and is kept across restarts, over `settings.toml`; "Reset to settings.toml" gives the file its say again.

## What differs from Noctalia

- Noctalia blurs what is behind its surfaces. Panels and dialogs blur through `BlurArea` under the `soft` and `glass` transparencies, but only on a compositor with the protocol (niri 26.04, Hyprland 0.56); elsewhere, sway included, they tint only, and so does the lock screen.
- Palettes come from the ten built-in ones. A palette derived from the wallpaper needs an external generator and is not here.
- The font is the system's (`font`), and the icons are Tabler's SVG files in `icons/`, recoloured, instead of an icon font.
- The wallpaper changes by cross-fade only: atria has no shader hook for Noctalia's wipe, disc, honeycomb and the other transitions.
- The control center has no Weather, System or Screen Time tab: there is no service behind them. Monitor shows the brightness, CPU, memory, load and busiest processes, which is what `System` reads. The calendar shows no events.
- The launcher has no category field to read, so its categories are the applications' generic names. Emoji come from a list of about 450 in `panels/emoji.slint`, drawn in the system's emoji font. Applications are ranked and counted by the library, which keeps the launch counts across restarts.
- The clipboard keeps text only, and does not paste into the window that had the focus.
- The wallpaper selector lists PNG and JPEG files from `wallpaper-dir`; it has no monitor choice and no per-palette folders.
- A toast's progress bar assumes the six-second default; the library doesn't pass an application's own timeout on.
- The lock screen has no weather summary, no session buttons and no lock or unlock transition; the picture behind the box is tinted, not blurred.
- The dock sits at the bottom or the top only. It has no menu on a right click, no instance badge and no drag to reorder, and the icons grow in steps of 100 ms where Noctalia eases them every frame.
- The window switcher has the carousel and the icons styles; the compact and grid styles of Noctalia are not here. Where the compositor gives no window pictures, a card shows its application's icon.
- Screen off after idle uses sway's `output * power` and is shown only on sway.
- The settings window is a reduced set of the sections: it has no keybinds, widget editor, templates or plugin store, and it keeps its choices in `Saved`, never in `settings.toml`.
- No audio visualizer and no screen recorder: the library has no audio spectrum, and its captures are stills.
- Not built: desktop widgets, weather, screen time, shader transitions, wallpaper-derived palettes and screen corners.

## Dependencies

atria needs sway 1.11 or later ([install](../../docs/guide/install-other-distributions.md)). Each service says `not-running` while its daemon is missing, and the shell carries on without that part.

- **Daemons:**
  - NetworkManager for Wi-Fi and the Network tab;
  - BlueZ for Bluetooth and its pairing questions;
  - UPower for the battery, and power-profiles-daemon for the profile tile;
  - PipeWire and WirePlumber for audio and the OSD;
  - polkit and a running polkitd for the authentication prompt;
  - a desktop portal that knows the colour scheme (`xdg-desktop-portal-gnome` or `-gtk`) for `mode = "auto"`.
- **Fonts:** the system's; set `font` to use another.
- **Icons:** an icon theme for applications (Papirus, for one) in GTK's settings; the shell's own icons ship in `icons/`.
- **xdg-desktop-portal-wlr** for screen sharing.

## Install

With the home-manager module, point `programs.atria.configDir` at a copy of this directory.

Without it, copy the directory to `~/.config/atria` and start the shell from sway's config:

```sh
cp -r examples/noctria ~/.config/atria
```

```
exec atria
```

`atria check --deny-warnings --config examples/noctria` lints it. `atria msg reload` applies a change to the files.

## The sway snippet

The shell takes its bindings as handlers. On sway, `nop atria call NAME` reaches them without starting a process; `atria msg list` shows every handler and window.

```
# panels
bindsym $mod+space         nop atria call toggle-launcher
bindsym $mod+c             nop atria call toggle-control-center home
bindsym $mod+Shift+c       nop atria call toggle-control-center notifications
bindsym $mod+v             nop atria call toggle-clipboard
bindsym $mod+w             nop atria call toggle-wallpaper
bindsym $mod+Shift+e       nop atria call toggle-session
bindsym $mod+comma         nop atria call toggle-settings
# the lock, and the window switcher: Alt+Tab closes when Alt is let go
bindsym $mod+l             nop atria call lock
bindsym Mod1+Tab           nop atria call switcher-next
bindsym Mod1+Shift+Tab     nop atria call switcher-prev
bindsym --release Alt_L    nop atria call switcher-commit
bindsym $mod+Tab           nop atria call switcher-show
# the OSD follows the services, so the keys only change the volume and the brightness
bindsym XF86AudioRaiseVolume  exec wpctl set-volume -l 1 @DEFAULT_AUDIO_SINK@ 5%+
bindsym XF86AudioLowerVolume  exec wpctl set-volume @DEFAULT_AUDIO_SINK@ 5%-
bindsym XF86AudioMute         exec wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle
bindsym XF86MonBrightnessUp   exec brightnessctl set 5%+
bindsym XF86MonBrightnessDown exec brightnessctl set 5%-
```

`atria msg call osd KIND LEVEL MUTED MESSAGE` shows the OSD for a script's own value, and `atria msg call dmenu` is the launcher as a menu. `toggle-control-center` takes `home`, `media`, `audio`, `monitor`, `power`, `network`, `bluetooth`, `calendar` or `notifications`.

The bar floats and reserves its space; thin borders and small gaps go well with it:

```
default_border pixel 1
default_floating_border pixel 1
gaps inner 8
gaps outer 0
```

## Settings

`settings.toml` lists every setting with its default and a line on what it does; `settings.slint` declares them.

| Group | Keys | Sets |
|---|---|---|
| theme | `mode`, `palette`, `pure-black` | dark, light or the desktop's scheme; one of ten palettes; a black surface |
| appearance | `font`, `scale`, `font-scale`, `radius-scale`, `animation-speed`, `shadow-alpha`, `shadow-direction`, `transparency`, `panel-borders` | the text font and the sizes; shadows, tint and outlines |
| bar | `bar-position`, `bar-thickness`, `bar-opacity`, `bar-radius`, `bar-margin-*`, `bar-padding`, `bar-widget-spacing`, `bar-shadow`, `bar-auto-hide`, `bar-reserve-space`, `bar-capsule`, `bar-start`, `bar-center`, `bar-end` | the bar's place, size and widgets |
| widgets | `clock-format`, `workspace-style`, `tray-drawer`, `battery-mode`, `show-volume-label` | how single widgets look |
| notifications, osd | `notification-*`, `max-visible`, `show-actions`, `osd-*` | where and how long toasts and the OSD show |
| clock, avatar | `time-format`, `date-format`, `avatar-path`, `circular-avatar`, `display-name`, `show-host` | the user card and the lock's time |
| control center | `cc-sidebar`, `cc-shortcuts`, `night-temperature` | the sidebar, the Home tiles, the Night Light's kelvin |
| launcher, clipboard, session | `launcher-*`, `track-usage`, `clipboard-quota`, `session-*` | layout, views and pins; the history's size; the actions and their countdown |
| wallpaper | `wallpaper-dir`, `wallpaper-fill`, `wallpaper-transition-ms`, `wallpaper-rotate-seconds` | the folder, how a picture fills the output, the fade and the rotation |
| lock | `lock-wallpaper`, `idle-lock-seconds`, `idle-screen-off-seconds`, `[atria.lock.methods.<id>]` | the picture behind the lock, the idle timeouts (0 is off), the authentication methods |
| dock | `dock`, `dock-position`, `dock-pinned`, `dock-icon-size`, `dock-magnification`, `dock-auto-hide` | the dock |
| switcher | `switcher-style` | carousel or icons |

What the settings window changes is kept in `Saved` and wins over the file until "Reset to settings.toml".

## Media

The pictures are made by `cargo run -p atria-e2e --example media -- examples/noctria OUT` from `media.toml`, in a private session with the system's fonts.
