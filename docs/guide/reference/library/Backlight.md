# Backlight

A global of the `@atria` library, declared in `backlight.slint`.

The screen's and the keyboard's backlights, from the backlight service.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the backlights can be read from sysfs; `screens` and `keyboards` are empty while they can't, and while the machine has none. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `screens` | `in` | \[[`BacklightDevice`](BacklightDevice.md)\] | Every screen's backlight, by the kernel's interface type as other tools prefer them (ACPI `firmware`, then `platform`, then the GPU's `raw` register, then any other type), then by name: the first is the one to show. The `id`s stay while the device exists. |
| `has-screen` | `in` | `bool` | Whether `screen` is known: it is meaningful only while this is true. |
| `screen` | `in` | [`BacklightDevice`](BacklightDevice.md) | The main screen backlight, the first of `screens`: the one to show; meaningful while `has-screen`. |
| `keyboards` | `in` | \[[`BacklightDevice`](BacklightDevice.md)\] | Every keyboard backlight, by the kernel's name (LEDs of the `leds` class named `…kbd_backlight`), usually none or one. Its brightness has few steps and 0 is a normal state, off. The `id`s stay while the device exists. Empty while `available` is false.<br><br>Kept current only while a counting window reads it. |
| `has-keyboard` | `in` | `bool` | Whether `keyboard` is known: it is meaningful only while this is true. |
| `keyboard` | `in` | [`BacklightDevice`](BacklightDevice.md) | The first of `keyboards`; meaningful while `has-keyboard`.<br><br>Kept current only while a counting window reads it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-brightness(device-id: string, brightness: float)` | setter on `device-id` | Sets the device `device-id`, a screen's or a keyboard's, to `brightness`, absolute: 0 to 1.<br><br>The brightness is rounded to the nearest of the device's steps, so `k / steps` sets step `k` exactly. One outside 0 to 1 is clamped and NaN is ignored. For a screen, above 0 never writes step 0, which switches some panels off; exactly 0 does. A keyboard takes its nearest step, 0 included. A newer value for a device replaces one that waits. |
| `callback step-brightness(device-id: string, steps: int)` | command | Moves the device `device-id`, a screen's or a keyboard's, by `steps` of its own hardware steps.<br><br>What a key or the wheel does: one step whatever the device's scale, up for a positive number. It stops at the highest step and, for a screen, at step 1, so a key never switches a panel off (`set-brightness` with 0 does); a keyboard goes down to 0. Steps in a row add up, also before the first one has reached the device. |

## Events

A window gets an event by declaring its handler as a public callback.

| Handler | When |
|---|---|
| `backlight-screen-changed(id: string, brightness: float)` | A screen's brightness changed, whoever changed it (a key, another program). Never for the first state after the service starts, or for a screen that appeared. |
| `backlight-keyboard-changed(id: string, brightness: float)` | A keyboard's brightness changed, whoever changed it (a key, the firmware, another program). Never for the first state after the service starts, or for a keyboard that appeared. Apart from `backlight-screen-changed`, which a screen's display answers. |

## Use

```slint
import { Backlight } from "@atria/backlight.slint";
```

Shown in `examples/features/backlight`, `examples/cytria`, `examples/gnotria`, `examples/lock-shell` and 5 more.

How-to: [An OSD](../../how-to/osd.md).
