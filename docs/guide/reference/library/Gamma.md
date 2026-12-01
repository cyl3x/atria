# Gamma

A global of the `@atria` library, declared in `gamma.slint`.

The colour temperature and brightness of the outputs (night light), on any compositor with
`wlr-gamma-control`, from the protocols service.

The compositor keeps a gamma table for as long as the client that set it holds it: a table is
reset when the shell exits, restarts or crashes, and when another client (gammastep, wlsunset)
takes the output. `set` and `reset` are for the run of the shell; a `GammaLease` holds a tint
for as long as the element exists. While no tint is set, nothing is held, and the outputs are as
the compositor shows them.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the compositor and the compositor has `wlr-gamma-control`; `availability` is `not-supported` when it hasn't. The list is empty while it isn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `outputs` | `in` | \[[`GammaOutput`](GammaOutput.md)\] | Every output, by name, with its tint. The `id`s stay put.<br><br>Kept current only while a counting window reads it. |
| `leased` | `in` | `bool` | Whether a `GammaLease` holds the tint of every output that has none of its own. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set(output-id: string, temperature: int, brightness: float)` | setter on `output-id` | Tints the output `output-id` until `reset` or the end of the shell's run.<br><br>It beats `set-all` and a `GammaLease` for that output. The temperature is in kelvin, 1000 to 10000 (6500 is neutral, lower is warmer), the brightness 0.1 to 1; values outside are brought in. |
| `callback set-all(temperature: int, brightness: float)` | setter | Tints every output, the ones that appear later too, except those with a tint of their own, until `reset-all` or the end of the shell's run. A `GammaLease` shows over it while it exists. `temperature` and `brightness` are as for `set`. |
| `callback reset(output-id: string)` | command | Takes the tint off the output `output-id`, whatever `set-all` says; a later `set` tints it again. |
| `callback reset-all()` | command | Takes every tint off. |

## Use

```slint
import { Gamma } from "@atria/gamma.slint";
```

Shown in `examples/features/gamma`, `examples/gnotria`, `examples/noctria`, `examples/features/leases`.

How-to: [Dim and lock when idle](../../how-to/idle.md), [Override a setting for a while](../../how-to/leases.md).
