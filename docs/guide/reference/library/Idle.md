# Idle

A global of the `@atria` library, declared in `idle.slint`.

Whether the user has been idle, on any compositor with `ext-idle-notify-v1`, from the protocols
service.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the compositor and the compositor has `ext-idle-notify-v1` and a seat to watch; `availability` is `not-supported` when it hasn't. `idle-for` is false while it isn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |

## Queries

| Signature | Description |
|---|---|
| `pure callback idle-for(timeout: duration) -> bool` | Whether the user has had no keyboard or pointer input, and nothing inhibiting idle (a video playing), for `timeout`: true from that long after the last input until the next input, false before the compositor reports it, while the compositor lacks the protocol, and for a timeout of 0. Write the call first, as `Idle.idle-for(2min) && !inhibited`: after an `\|\|` or `&&` that skips it, it doesn't watch the timeout.<br><br>The answer arrives later: until it does, this returns `false`. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |

## Use

```slint
import { Idle } from "@atria/idle.slint";
```

Shown in `examples/features/idle`, `examples/noctria`.

How-to: [Dim and lock when idle](../../how-to/idle.md).
