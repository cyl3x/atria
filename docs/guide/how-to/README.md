# How-to pages

One page per task a config author has. Each follows [the how-to template](../../guidelines/documentation.md#how-to-pages): a goal line, a config that [`atria check --deny-warnings`](../reference/cli.md) loads (or a fragment, marked), how to adapt it, the traps, and a `Reference:` line. What a name means is in the reference, which these pages link to instead of repeating; the reasons are in [the concepts](../concepts.md).

## Setup

- [Install and start atria](install.md): home-manager, the NixOS module, without home-manager or Nix, and how the compositor starts it.

## Windows

- [A bar on every output](bar-per-output.md): one bar per output, or on chosen ones, and a panel on the clicked bar's output.
- [A window that fades in and out](fade-window.md): `linger` with `Surface.visible`, and `Appear`.
- [Blur behind a window](blur.md): `BlurArea`, and which compositors blur.
- [A dropdown and a context menu](popup-menu.md): a `PopupWindow` under a button and at the pointer.
- [Reserving space for data that arrives late](reserve-space.md): a dropdown that does not jump.
- [A panel the bar opens](panel-window.md): a window of its own, closed on Escape.
- [A window that opens on a tab](window-argument.md): `Shell.show-with`, `Surface.argument` and `group`.
- [A window that cleans up after itself](window-lifecycle.md): the `shown()` and `hidden()` events.
- [A key that opens a window or acts](key-binding.md): `nop atria toggle`, handlers and deferred answers.
- [A window that takes keys](keyboard-focus.md): `keyboard-focus`, `forward-focus`, Escape and `Keyboard.send`.
- [An OSD](osd.md): the volume or the brightness for a moment after it changed.
- [A window that shows itself](dialog.md): `shown-while`.
- [A window the compositor manages](normal-window.md): `NormalWindow`, floating or tiled.
- [A window that asks for consent](consent.md): `Armed`, and a second press.
- [Notification banners](notification-banners.md) and [a notification centre](notification-centre.md).
- [A dock](dock.md): icons along the bottom, revealed at the edge.
- [A power menu](power-menu.md): lock, log out, suspend, reboot and power off.

## Shell parts

- [A lock screen](lock-screen.md): a lock window per output, PAM's questions, passive methods.
- [Dim and lock when idle](idle.md): `Idle.idle-for`, `GammaLease`, `Lock.lock`.
- [Keep a server or a watcher running while nothing is shown](logic-without-a-window.md): servers, agents, watchers and handlers.
- [An application launcher](launcher.md): search, your own items and a calculator.
- [A system tray](tray.md): icons, clicks and an item's menu.
- [A clipboard history](clipboard.md).
- [Dragging text and files in and out of windows](drag-and-drop.md): `DropArea`, `DragArea`, `DragData`.
- [Wi-Fi networks](wifi.md) and [a password dialog for NetworkManager](wifi-password.md).
- [Bluetooth devices and pairing requests](bluetooth.md).
- [An authentication dialog](polkit.md) and [a passphrase dialog](pinentry.md).
- [A screenshot tool](screenshot.md) and [a screen-share chooser](screen-share-chooser.md).
- [A drawing overlay](drawing-overlay.md): annotations over every output.
- [A greeter](greeter.md): a greetd login screen.
- [A mixer](mixer.md) and [a calendar](calendar.md).
- [A service in Rust](rust-service.md): when a script service is not enough.

## Controls

- [A slider bound to a service](slider.md).
- [Hover, clicks with any button and wheel steps](hover-and-clicks.md).
- [Touch keys](touch.md): an on-screen keyboard.
- [A reusable control](component.md).
- [A switch bound to a service](toggle.md).
- [Tooltips](tooltips.md).
- [Keyboard navigation](key-navigation.md): arrows and a D-pad over your controls.

## Data

- [A list from a service](service-list.md): the unavailable and empty states, `ListView`.
- [Ticking only while shown](timer-while-shown.md): rate queries, sources and timers.
- [Workspaces with their front window](workspaces.md).
- [A taskbar](window-list.md).
- [A keyboard layout indicator](keyboard-layout.md).
- [A microphone, camera and screen indicator](privacy-indicator.md).
- [The active player and its position](media-player.md).
- [A wallpaper](wallpaper.md).
- [Running a command](commands.md): `Exec`, and `Sources` for output and files.
- [A value from your own program](script-service.md): a script that prints JSON lines, and `script-interval`.
- [Data from the web](web-data.md): curl and jq in a script, API keys, pictures.
- [Show a call's progress and failure](attempts.md): `<action>-attempt`, a spinner and a reason.
- [Find what costs](find-what-costs.md): `msg stats` by symptom.

## Look and settings

- [Let the user set values and colours in `settings.toml`](theme.md).
- [Share a value between windows](shared-state.md).
- [Override a setting for a while](leases.md): do-not-disturb for an hour, a profile, a tint.

Lists of rows are [`Lists`](../lists.md), a command or a file as a global is [a script service](../script-services.md) (the how-to: [a value from your own program](script-service.md)), and what a service costs while a window is hidden is [counting windows](../concepts.md#counting-windows).
