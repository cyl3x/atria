# System

A global of the `@atria` library, declared in `system.slint`.

CPU, memory, uptime, load, temperature sensors, disk usage, and the busiest processes, from the
system service, which reads `/proc`, `/sys` and `statvfs`.

Nothing announces these values, so they are read on a timer, and only while a counting window
reads them: `cpu`, `memory`, `load` and `uptime` are one sample, as are the two process lists.
The temperature sensors are read for the `System.sensors(selector)` calls a counting window's
binding makes, which some drivers make slow, so a window calls it only where it shows them. The
disk sizes are read for the `System.disk(path)` calls the same way, which costs one `statvfs`
per asked path every 30 seconds while shown.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `host-name` | `in` | `string` | The machine's name, as `hostname` prints it. Read when the service starts: a change while the shell runs shows after a restart. |
| `os-name` | `in` | `string` | The operating system's name, as its `os-release` calls it (`PRETTY_NAME`, else `NAME`), such as `Fedora Linux 40 (Workstation)`; empty when unknown. Read when the service starts. |
| `cpu-model` | `in` | `string` | The first processor's model, as `/proc/cpuinfo` names it, such as `13th Gen Intel(R) Core(TM) i7-1365U`; empty where the kernel gives none. Read when the service starts. |
| `has-cpu` | `in` | `bool` | Whether `cpu` is known: it is meaningful only while this is true. |
| `cpu` | `in` | [`SystemCpu`](SystemCpu.md) | CPU usage; meaningful while `has-cpu`, one interval after it is first read.<br><br>Read every 2 s while a counting window reads it, or at the shortest interval a binding asks with `cpu-every(interval)`. |
| `has-memory` | `in` | `bool` | Whether `memory` is known: it is meaningful only while this is true. |
| `memory` | `in` | [`SystemMemory`](SystemMemory.md) | Memory and swap; meaningful while `has-memory`.<br><br>Read every 2 s while a counting window reads it, or at the shortest interval a binding asks with `memory-every(interval)`. |
| `has-load` | `in` | `bool` | Whether `load` is known: it is meaningful only while this is true. |
| `load` | `in` | [`SystemLoad`](SystemLoad.md) | The load average; meaningful while `has-load`.<br><br>Read every 2 s while a counting window reads it, or at the shortest interval a binding asks with `load-every(interval)`. |
| `has-uptime` | `in` | `bool` | Whether `uptime` is known: it is meaningful only while this is true. |
| `uptime` | `in` | `duration` | The time since boot; meaningful while `has-uptime`.<br><br>Read every 2 s while a counting window reads it, or at the shortest interval a binding asks with `uptime-every(interval)`. |
| `processes` | `in` | \[[`SystemProcess`](SystemProcess.md)\] | The ten processes using the most CPU, the busiest first, keyed by `id`, from the second read on.<br><br>Read every 3 s while a counting window reads it, or at the shortest interval a binding asks with `processes-every(interval)`. |
| `processes-by-memory` | `in` | \[[`SystemProcess`](SystemProcess.md)\] | The ten processes using the most memory, the biggest first, keyed by `id`; read together with `processes`, so it fills at the same time.<br><br>Read every 3 s while a counting window reads it, or at the shortest interval a binding asks with `processes-by-memory-every(interval)`. |

## Queries

| Signature | Description |
|---|---|
| `pure callback cpu-every(interval: duration) -> SystemCpu` | `cpu`, read at least every `interval` while the window counts, and the same value as the property: every reader sees it at the shortest interval asked. An interval of 0 asks nothing; one under 100 ms reads every 100 ms. |
| `pure callback memory-every(interval: duration) -> SystemMemory` | `memory`, read at least every `interval` while the window counts, and the same value as the property: every reader sees it at the shortest interval asked. An interval of 0 asks nothing; one under 100 ms reads every 100 ms. |
| `pure callback load-every(interval: duration) -> SystemLoad` | `load`, read at least every `interval` while the window counts, and the same value as the property: every reader sees it at the shortest interval asked. An interval of 0 asks nothing; one under 100 ms reads every 100 ms. |
| `pure callback uptime-every(interval: duration) -> duration` | `uptime`, read at least every `interval` while the window counts, and the same value as the property: every reader sees it at the shortest interval asked. An interval of 0 asks nothing; one under 100 ms reads every 100 ms. |
| `pure callback processes-every(interval: duration) -> [SystemProcess]` | `processes`, read at least every `interval` while the window counts, and the same value as the property: every reader sees it at the shortest interval asked. An interval of 0 asks nothing; one under 100 ms reads every 100 ms. |
| `pure callback processes-by-memory-every(interval: duration) -> [SystemProcess]` | `processes-by-memory`, read at least every `interval` while the window counts, and the same value as the property: every reader sees it at the shortest interval asked. An interval of 0 asks nothing; one under 100 ms reads every 100 ms. |
| `pure callback sensors(selector: string) -> [SystemSensor]` | The sensors one selector matches, one row each, by device and then sensor number; empty until the first read. A sensor that can't be read is left out, and so is a device that is off, so reading doesn't wake it.<br><br>The selector is `cpu`, the CPU's sensor, found automatically (`coretemp`'s package, `k10temp`'s or `zenpower`'s `Tdie`, then `Tctl`, `cpu_thermal`); `device/label`, one sensor of a hwmon device, such as `dell_ddv/CPU`; `device`, all of that device's sensors, such as `nvme`; or `*`, every sensor. One that matches nothing answers an empty list. Ask for `*` only where all are listed, since every sensor read costs.<br><br>The sensors are read while a counting window's binding calls this, once for the selectors of all windows together, at once and then at the shortest rate any of `cpu`, `memory`, `load` and `uptime` is read at, or every 3 seconds without one. A binding that skips the call reads nothing, and an element that is only invisible still evaluates a `for` over it: put the call under an `if` that follows what is shown.<br><br>The answer arrives later: until it does, this returns an empty list. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback disk(path: string) -> SystemDisk` | The size of the filesystem `path` is on, in bytes; all 0 (`total` is 0) before the first read.<br><br>The disks are read at once for every path a counting window's binding calls this with, then every 30 seconds while any is shown: one `statvfs` per asked path, all in one pass on the blocking pool. A path that can't be read keeps its last answer and is logged at `warn`. A hung network mount holds that pass, so the passes never pile up, and the other paths answer late.<br><br>The answer arrives later: until it does, this returns one whose fields are all zero, empty or false. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback signal-attempt(process-id: string) -> SystemAttempt` | How the latest `signal` call on this process-id went: its `AttemptStatus` and, while it has `failed`, the `failure`. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback signal(process-id: string, signal: SystemSignal)` | command | Sends a signal to a process the user owns. Its attempt (`signal-attempt`) is `busy` while the signal is sent, then `done`, or `failed`: `not-found` for a process that ended, `not-allowed` for another user's, `invalid` for an id that isn't one, `failed` with the kernel's message. Refused at once while the service isn't running. |

## Use

```slint
import { System } from "@atria/system.slint";
```

Shown in `examples/features/system`, `examples/cytria`, `examples/noctria`, `examples/features/demand` and 2 more.

How-to: [Ticking only while shown](../../how-to/timer-while-shown.md).
