# Power

A global of the `@atria` library, declared in `power.slint`.

Batteries and the power profile, from the power service on UPower and power-profiles-daemon (or
a daemon with its interface, such as tlp-pd). Each daemon's part comes and goes with it: a
desktop may have profiles but no battery, a laptop with TLP a battery but no profiles.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches UPower or a power profiles daemon; the rest is empty while it reaches neither. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `upower-available` | `in` | `bool` | Whether UPower answers: `on-battery`, `summary`, and `devices` are empty while it doesn't. True on a desktop without a battery; `has-summary` says whether a battery powers the computer. |
| `on-battery` | `in` | `bool` | Whether the computer runs on battery. |
| `has-summary` | `in` | `bool` | Whether a battery powers the computer, so `summary` means something; a desktop has none. |
| `summary` | `in` | [`PowerCharge`](PowerCharge.md) | The computer's batteries together: what a bar shows. |
| `devices` | `in` | \[[`PowerDevice`](PowerDevice.md)\] | Every device with a battery, keyed by `id`: the computer's batteries and UPS first, then peripherals, each group by `id`. |
| `profiles-available` | `in` | `bool` | Whether a power profiles daemon answers: `profile`, `profiles`, and `has-performance-degraded` are empty while it doesn't. |
| `profile` | `in` | `string` | The power profile in effect, such as `balanced`. |
| `profiles` | `in` | \[`string`\] | The profiles this computer offers, in the daemon's order (`power-saver`, `balanced`, and `performance` where a driver supports it). The names are the daemon's own. |
| `has-performance-degraded` | `in` | `bool` | Whether the `performance` profile runs slower than it should. |
| `performance-degraded` | `in` | `string` | Why the `performance` profile runs slower than it should, such as `lap-detected`; meaningful while `has-performance-degraded`. |
| `profile-leased` | `in` | `bool` | Whether a lease holds the profile: `lease-profile` was called and neither `release-profile`, its end, nor a change of the profile by anyone else has ended it. |
| `has-profile-lease-end` | `in` | `bool` | Whether the lease ends by itself: it was taken with a duration. |
| `profile-lease-end` | `in` | `float` | When the lease ends, in seconds since the Unix epoch (`Clock.now`'s unit); meaningful while `has-profile-lease-end`. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-profile(profile: string)` | setter | Makes `profile`, one of `profiles`, the one in effect. A name the daemon doesn't offer is dropped. |
| `callback lease-profile(profile: string, duration: duration)` | command | Holds `profile`, one of `profiles`, for `duration`, or until `release-profile` when it is 0. When the lease ends, the profile found when it began comes back, unless the profile is another one by then: a change by anyone else, `set-profile` included, ends the lease and wins. A lease taken over a lease goes back to the first one's profile. The lease survives a restart of the shell, which resumes it. |
| `callback release-profile()` | command | Ends the lease now; does nothing without one. |

## Events

A window gets an event by declaring its handler as a public callback.

| Handler | When |
|---|---|
| `power-battery-low(level: float)` | The computer's battery is discharging and its charge is below one of the levels of a `PowerBatteryAlert`: `level` is the lowest it is below, as in `PowerBatteryAlert.levels`. It is sent once per crossing, and also when the battery is already below a level at the first reading or when the level is first wanted. A level is armed again when the battery charges or rises 2 percentage points above it. |

## Use

```slint
import { Power } from "@atria/power.slint";
```

Shown in `examples/features/power`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 1 more.

How-to: [Override a setting for a while](../../how-to/leases.md).
