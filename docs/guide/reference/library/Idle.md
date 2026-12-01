# Idle

A global of the `@atria` library, declared in `idle.slint`.

Whether the user has been idle, and what keeps the session from going idle: the compositor's
idle notifications and the programs that inhibit through `org.freedesktop.ScreenSaver` or a
logind lock.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the compositor and the compositor has `ext-idle-notify-v1` and a seat to watch; `availability` is `not-supported` when it hasn't. `idle-for` is false while it isn't. The inhibitors have their own `inhibitors-available`. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `inhibitors-available` | `in` | `bool` | Whether the inhibitors can be listed: an `IdleInhibitorServer` is placed, or logind is followed, which it is while a window reads `inhibited` or `inhibitors` or asks `idle-for`. `inhibited` and `inhibitors` are empty while it isn't, and `idle-for` then follows the compositor alone. |
| `serving` | `in` | `bool` | Whether the shell serves `org.freedesktop.ScreenSaver`: only while an `IdleInhibitorServer` is placed, and false while another program owns the name, which then gets the programs' requests; the shell serves it when that program leaves. |
| `inhibited` | `in` | `bool` | Whether anything keeps the session from idling: `inhibitors` isn't empty. `idle-for` is false while this is true.<br><br>Kept current only while a counting window reads it.<br><br>Kept current only while a counting window reads it. |
| `inhibitors` | `in` | \[[`IdleInhibitor`](IdleInhibitor.md)\] | Every inhibitor: the programs that called `org.freedesktop.ScreenSaver.Inhibit`, newest first, then logind's locks that block `idle` and belong to this user's account, to root or to a system service; another account's lock keeps nothing from idling. When logind blocks `idle` without naming a holder, one row stands for it, named `logind`. A program that leaves the bus or calls `UnInhibit` leaves the list.<br><br>Kept current only while a counting window reads it. |

## Queries

| Signature | Description |
|---|---|
| `pure callback idle-for(timeout: duration) -> bool` | Whether the user has had no keyboard or pointer input for `timeout`, and nothing inhibits idle.<br><br>True from `timeout` after the last input until the next input. False before the compositor reports it, while the compositor lacks the protocol, while `inhibited`, and for a timeout of 0. A window's `inhibit-idle` keeps the compositor from reporting.<br><br>The answer arrives later: until it does, this returns `false`. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |

## Use

```slint
import { Idle } from "@atria/idle.slint";
```

Shown in `examples/features/idle`, `examples/noctria`.

How-to: [Dim and lock when idle](../../how-to/idle.md).
