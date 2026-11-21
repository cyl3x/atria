# SystemMemory

A struct of the `@atria` library, declared in `system.slint`.

Memory and swap, in bytes.

```slint
import { SystemMemory } from "@atria/system.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `total` | `float` | All usable memory. |
| `available` | `float` | What can be used without swapping: free memory and caches that can be dropped. Used memory is `total - available`. |
| `cached` | `float` | The page cache, which the kernel drops when memory is needed; part of `available`, not additional to it. |
| `swap-total` | `float` | All swap; 0 without swap. |
| `swap-free` | `float` | Unused swap. |
