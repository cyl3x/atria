# Outputs

A global of the `@atria` library, declared in `outputs.slint`.

The outputs (monitors) the compositor has and how they are set up, on any compositor with
`wlr-output-management`, from the protocols service.

Changing outputs is a transaction. `set-…` stages a property of an output and changes nothing
on screen; `apply` tests everything staged and applies it at once, and unless `confirm` comes
within the timeout given to `apply`, the previous setup is restored. `status` says whether the
new setup waits for its confirmation or was taken back; `apply-attempt` and `test-attempt` say
how the last `apply` and `test` went. A change works from anywhere, a key binding or
`atria msg action` included: no window has to read `heads`, and staged changes keep the outputs
bound until they are applied or discarded.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the compositor and the compositor has `wlr-output-management`; `availability` is `not-supported` when it hasn't. The rest is empty while it isn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `heads` | `in` | \[[`OutputHead`](OutputHead.md)\] | Every output, switched on or off, in the order the compositor announced them. The `id`s stay put.<br><br>Kept current only while a counting window reads it. |
| `staged` | `in` | `bool` | Whether changes are staged and not yet applied. |
| `status` | `in` | [`OutputStatus`](OutputStatus.md) | Whether the new setup waits for its confirmation, or was taken back. |
| `confirm-timeout` | `in` | `duration` | While `status` is `confirming`: the time `apply` gave to confirm. A config counts down from the moment `status` becomes `confirming`. |

## Queries

| Signature | Description |
|---|---|
| `pure callback test-attempt() -> OutputAttempt` | How the latest `test` call went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |
| `pure callback apply-attempt() -> OutputAttempt` | How the latest `apply` call went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-enabled(output-id: string, enabled: bool)` | setter on `output-id` | Stages turning the output `output-id` on or off. At least one output has to stay on. |
| `callback set-mode(output-id: string, mode-id: string)` | setter on `output-id` | Stages the mode `mode-id` (`OutputMode.id`) of the output `output-id`. |
| `callback set-scale(output-id: string, scale: float)` | setter on `output-id` | Stages the scale of the output `output-id`, above 0. |
| `callback set-transform(output-id: string, transform: OutputTransform)` | setter on `output-id` | Stages rotating or flipping the output `output-id`. |
| `callback set-position(output-id: string, x: int, y: int)` | setter on `output-id` | Stages moving the top-left corner of the output `output-id` to `x` and `y`, in logical pixels. |
| `callback set-adaptive-sync(output-id: string, enabled: bool)` | setter on `output-id` | Stages adaptive sync of the output `output-id` on or off. |
| `callback test()` | command | Asks the compositor whether it would take the staged changes, without applying them. Its attempt (`test-attempt`) is `busy` until the compositor answers, then `done` if it would take them, or `failed`: `refused`, `outdated` (the outputs changed meanwhile: try again), `invalid` (nothing staged, an unknown output or mode, a scale of 0 or less, no output left on), `not-allowed` (a `test` or an `apply` is out, or waits for its confirmation). |
| `callback apply(confirm-within: duration)` | command | Tests the staged changes and applies them as one transaction.<br><br>With a `confirm-within` above 0 the new setup is taken back unless `confirm` is called within it; 0 keeps it at once. Its attempt (`apply-attempt`) is `busy` until the new setup is in effect, then `done` (`status` is `confirming` while it waits for the confirmation), or `failed` as `test-attempt` is, with `not-allowed` while an earlier `test` or `apply` is out or waits for its confirmation. One sent while the service is unavailable fails `unavailable` at once. |
| `callback confirm()` | command | Keeps the new setup that waits for its confirmation. |
| `callback revert()` | command | Takes the new setup that waits for its confirmation back, now. |
| `callback discard()` | command | Drops the staged changes. |

## Use

```slint
import { Outputs } from "@atria/outputs.slint";
```

Shown in `examples/features/outputs`, `examples/cytria`, `examples/features/capture`, `examples/features/chooser`.

How-to: [A screen-share chooser](../../how-to/screen-share-chooser.md).
