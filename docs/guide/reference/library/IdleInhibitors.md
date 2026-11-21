# IdleInhibitors

A global of the `@atria` library, declared in `idleinhibitors.slint`.

The programs that keep the session from going idle, and whether the shell serves
`org.freedesktop.ScreenSaver` for them.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service runs: it does while another program owns `org.freedesktop.ScreenSaver` (`serving` is false then), and logind's locks still show. `inhibitors` is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `serving` | `in` | `bool` | Whether the shell serves `org.freedesktop.ScreenSaver`: false while another program owns the name, which then gets the programs' requests; the shell serves it when that program leaves. |
| `inhibited` | `in` | `bool` | Whether anything keeps the session from idling: `inhibitors` isn't empty. A config holds its idle actions (`Idle.idle-for` turning true) while this is true.<br><br>Kept current only while a counting window reads it. |
| `inhibitors` | `in` | \[[`IdleInhibitor`](IdleInhibitor.md)\] | Every inhibitor: the programs that called `org.freedesktop.ScreenSaver.Inhibit`, newest first, then logind's locks that block `idle` and belong to this user's account, to root or to a system service; another account's lock keeps nothing from idling. A program that leaves the bus or calls `UnInhibit` leaves the list.<br><br>Kept current only while a counting window reads it. |

## Use

```slint
import { IdleInhibitors } from "@atria/idleinhibitors.slint";
```

Shown in `examples/noctria`, `examples/features/idle`.

How-to: [Dim and lock when idle](../../how-to/idle.md).
