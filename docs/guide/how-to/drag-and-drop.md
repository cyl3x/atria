# Dragging text and files in and out of windows

To take text or files dropped from other programs, put a `DropArea` in the window and read the drop with `DragData.read`.

```slint
import { DragData, LayerWindow } from "@atria/lib.slint";

export component DropTarget inherits LayerWindow {
    namespace: "drop-target";
    anchors: { bottom: true, right: true };
    margins: { bottom: 16px, right: 16px };
    width: 220px;
    height: 80px;
    background: transparent;

    property <int> drops: 0;
    property <string> last: "nothing yet";

    area := DropArea {
        // runs with every move over the area, once the content is read
        can-drop(event) => { return event.proposed-action; }
        dropped(event) => {
            root.drops += 1;
            root.last = DragData.read(event.data).text;
            return event.proposed-action;
        }
    }

    Rectangle {
        background: area.has-drag ? #4060a0 : #303030;
        animate background { duration: 100ms; }
        border-radius: 8px;
        Text {
            text: area.has-drag ? "Drop here" : "Dropped \{root.drops}: \{root.last}";
            color: white;
        }
    }
}
```

**Adapting it**
- To take only some drops, return `DragAction.none` from `can-drop` for the rest; it runs for each move over the area.
- To use files, read `DragData.read(event.data).paths`; for both text and files, read once into a `let`.
- To show a drag over the area, bind to the `DropArea`'s `has-drag`.
- To accept a drag from this shell's own `DragArea`, do nothing: it arrives as a text or paths.

**Traps**
- Anything other than a text or a local file list is refused, and `can-drop` never runs for it.
- The window needs a compositor with `wl_data_device_manager`.

## Dragging out

To let a window drag text or files out, give a `DragArea` data built with `DragData.offer`:

```slint
import { DragData, LayerWindow } from "@atria/lib.slint";

export component DragSource inherits LayerWindow {
    namespace: "drag-source";
    anchors: { bottom: true, left: true };
    margins: { bottom: 16px, left: 16px };
    width: 220px;
    height: 80px;
    background: transparent;

    property <string> how: "not dragged yet";

    DragArea {
        data: DragData.offer({ text: "Hello from the shell" });
        allow-copy: true;
        drag-finished(action) => {
            root.how = action == DragAction.copy ? "copied"
                : action == DragAction.move ? "moved" : "cancelled";
        }

        Rectangle {
            background: #303060;
            border-radius: 8px;
            Text {
                text: "Drag me: \{root.how}";
                color: white;
            }
        }
    }
}
```

**Adapting it**
- To drag files, offer `paths` with absolute paths.
- To tell how the drag ended, read the action in `drag-finished`.
- To show an icon under the pointer, set `drag-image`.

**Traps**
- Whatever program is under the pointer gets the data when it asks: put no secret in it.
- Start drags from the window's content, not from a `PopupWindow`.

Reference: [`DragData`](../reference/library/DragData.md) (what a drop carries, the limits, what leaves), [`DragContent`](../reference/library/DragContent.md), [the Slint `DropArea`](https://docs.slint.dev/latest/docs/slint/reference/gestures/droparea/); the example [`examples/features/drag-data`](../../../examples/features/drag-data/shell.slint).
