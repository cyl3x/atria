# Events

A window declares a handler by its name as a public callback, and the runtime calls it when the global's event happens. Each row is the handler, the global that sends it and what it means; the global's page has the rest.

| Handler | Global | When |
|---|---|---|
| `audio-sink-changed(volume: float, muted: bool)` | [`Audio`](Audio.md) | The default output's volume or mute changed, whoever changed it (a key, a mixer, another program). Never for the first state after the service starts, for a device that appears, or when the default switches to another device. |
| `audio-source-changed(volume: float, muted: bool)` | [`Audio`](Audio.md) | The default input's volume or mute changed, as `audio-sink-changed` says of the output. |
| `audio-sink-mute-changed(muted: bool)` | [`Audio`](Audio.md) | The default output's mute changed; its volume may be the same. Sent next to `audio-sink-changed`: a volume change that leaves the mute alone calls only the `-changed` handler. |
| `audio-source-mute-changed(muted: bool)` | [`Audio`](Audio.md) | The default input's mute changed; its volume may be the same. Sent next to `audio-source-changed`. |
| `backlight-screen-changed(id: string, brightness: float)` | [`Backlight`](Backlight.md) | A screen's brightness changed, whoever changed it (a key, another program). Never for the first state after the service starts, or for a screen that appeared. |
| `backlight-keyboard-changed(id: string, brightness: float)` | [`Backlight`](Backlight.md) | A keyboard's brightness changed, whoever changed it (a key, the firmware, another program). Never for the first state after the service starts, or for a keyboard that appeared. Apart from `backlight-screen-changed`, which a screen's display answers. |
| `pad-key-pressed(key: PadKey)` | [`Pad`](Pad.md) | A key for the shell's wheel, panels, and menus, such as `up` or `confirm`. May return `EventResult`: `accept` takes the key. |
| `pad-button-changed(button: PadButton, pressed: bool)` | [`Pad`](Pad.md) | A button went down or up, such as `l2` or `guide`. |
| `pad-wheel-changed(open: bool)` | [`Pad`](Pad.md) | The wheel opened or closed. |
| `power-battery-low(level: float)` | [`Power`](Power.md) | The computer's battery is discharging and its charge is below one of the levels of a `PowerBatteryAlert`: `level` is the lowest it is below, as in `PowerBatteryAlert.levels`. It is sent once per crossing, and also when the battery is already below a level at the first reading or when the level is first wanted. A level is armed again when the battery charges or rises 2 percentage points above it. |
| `sketch-adjusted(property: SketchProperty, value: float, default: bool)` | [`Sketch`](Sketch.md) | A property changed by a scroll or a fill, for the feedback label. It reaches the window that acted. |
| `sketch-nothing-to-cancel()` | [`Sketch`](Sketch.md) | An escape with no stroke or shape to drop: the config ends the session. It reaches the window that acted. |
| `tray-menu-requested(item-id: string)` | [`Tray`](Tray.md) | A primary click on an item that only offers its menu (`menu-only`), or that doesn't handle a click (libappindicator's), and has a menu: show it, in a popup that calls `Tray.menu` with the `item-id`. An item without a menu gets the context-menu call instead. It reaches the window whose `Tray.activate` caused it, which on a per-output bar is the bar that was clicked, not the one on the focused output. |
