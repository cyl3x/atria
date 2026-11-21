# SystemProcess

A struct of the `@atria` library, declared in `system.slint`.

A process.

```slint
import { SystemProcess } from "@atria/system.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Which process it is, which `System.signal` takes; another process that later gets the same pid has another id. |
| `pid` | `int` | Its process id. |
| `name` | `string` | The executable's name, at most 15 characters. |
| `command` | `string` | Its command line; empty for kernel threads. |
| `cpu` | `float` | CPU usage over the last interval as a share of all CPUs together, 0 idle to 1 every CPU busy with it: like `SystemCpu.total`, so a process using one core of four is 0.25. |
| `memory` | `float` | Resident memory in bytes. |
| `signalable` | `bool` | Whether the user owns it, so `System.signal` can end it. |
