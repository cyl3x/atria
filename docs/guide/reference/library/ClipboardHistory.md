# ClipboardHistory

A component of the `@atria` library, declared in `clipboard.slint`.

Keeps the history of what is copied, from every selection, while it exists, also while every bar
is hidden: a copy made then would otherwise be lost.

It acts while it exists in a counting window. Elements in several windows are joined per
parameter.

Place it in a `Logic` window: it must work while no layer window is shown, and an `if` in a
hidden layer window doesn't update.

```slint
import { ClipboardHistory } from "@atria/clipboard.slint";
```

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `quota` | `in` | `float` | `1048576` | The most unpinned text the history keeps, in bytes; older entries go to fit it. The largest of every element's. A quota that is negative, not a number or a petabyte or more is 1 MiB. Elements in several windows join at the largest. |
