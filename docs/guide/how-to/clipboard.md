# A clipboard history

What was copied, and choosing an entry to copy again.

```slint
import { LayerWindow, Logic } from "@atria/lib.slint";
import { Clipboard, ClipboardHistory } from "@atria/clipboard.slint";
import { ListView } from "std-widgets.slint";

// the history keeps what was copied while nothing is shown: that is its use
export component History inherits Logic {
    ClipboardHistory { quota: 1048576; }
}

export component Picker inherits LayerWindow {
    namespace: "clipboard";
    starts-hidden: true;
    escape-hides: true;
    background: #303030;
    width: 360px;
    height: 300px;

    ListView {
        for entry in Clipboard.history: Rectangle {
            height: 28px;
            Text {
                text: (entry.pinned ? "* " : "") + (entry.text != "" ? entry.text : entry.mime-types[0]);
                color: white;
                overflow: elide;
            }
            TouchArea {
                // makes the entry the selection again
                clicked => { Clipboard.copy(entry.id); }
            }
        }
    }
}
```

- **The history is kept by `ClipboardHistory {}`**, placed in a `Logic` window: it keeps what is copied while nothing is shown. The history lives in memory and is gone when no element is placed; nothing reaches a log or a disk. `quota` (bytes, 1 MiB by default) bounds the text kept; a pinned entry stays when the quota evicts.
- **`Clipboard.history`** is newest copy first, keyed by `id`. A text entry has `text`; others keep `mime-types` and `size` only. A copy already in the history moves to the front. Only the `x-kde-passwordManagerHint` type keeps a copy out of the history: it is neither read nor kept. `wl-copy --sensitive` sets it; a password manager that doesn't is kept like any other copy.
- **Actions.** `copy(entry-id)` makes an entry the selection, `set-pinned(entry-id, pinned)`, `remove(entry-id)`, `clear-history()`, and `set-text(text)` makes any text the selection without a read of the clipboard.
- **The selection** (`Clipboard.selection`, while `has-selection`) is read only while a counting window reads it: reading it wakes the owner at every copy.
- **Needs** a compositor with `ext-data-control-v1` or `wlr-data-control` (`Clipboard.available` is false and `availability` `not-supported` without).
- **Pasting** into another application is not a service action: copy the entry, then the user pastes.

Reference: [`Clipboard`](../reference/library/Clipboard.md).
