# Anchors

A struct of the `@atria` library, declared in `window.slint`.

The output edges a window is anchored to. Anchored to two opposite edges, it stretches between
them; anchored to neither on an axis, it's centred on that axis.

```slint
import { Anchors } from "@atria/lib.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `top` | `bool` | Anchored to the top edge. |
| `bottom` | `bool` | Anchored to the bottom edge. |
| `left` | `bool` | Anchored to the left edge. |
| `right` | `bool` | Anchored to the right edge. |
