# Lists and memory

## `for` and `ListView`

A plain `for` builds a component for every row at once, visible or not. A `ListView` builds only the visible rows. Use `for` for short lists (workspaces, a handful of devices) and `ListView` for long ones (notification history, the application list, the clipboard); [`for-long`](../lints.md#for-long) finds the long ones.

Keep the work per row independent of the number of rows: do not count or search the whole list from inside a row's component. That is quadratic: a notification panel whose components looped over the whole list made a list of 100 entries take seconds to show a first frame. Notifications carry `group-index` and `group-size` for this reason: read them instead of counting.

## Counting with `Lists`

Slint cannot count, filter or sort a list, so a count with an invisible repeater that adds a one-pixel row per entry costs a component per row. `Lists` does it as a function call on the list, for counts, filters, finds, sorts and distinct values ([`Lists`](../lists.md)):

```slint
import { Lists, LayerWindow } from "@atria/lib.slint";
import { Notifications } from "@atria/notifications.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";

    Text {
        text: @tr("{} critical", Lists.count-notification(Notifications.notifications, [Lists.equals("urgency", "critical")]));
    }
}
```

A dropdown that opens empty and fills in later jumps: [reserve its space](../how-to/reserve-space.md).

## Binding loops

A repeated child that sizes itself from its parent while the parent sizes itself from its children is a binding loop, and so is `a: b + 1px; b: a + 1px;`. Slint refuses these at compile time, and `atria check` reports them with the loop spelled out:

```text
error: The binding for the property 'a' is part of a binding loop (root.a -> root.b -> root.a)
 --> shell.slint:4:26
  |
4 |     property <length> a: root.b + 1px;
  |                          ^^^^^^^^^^^^^
5 |     property <length> b: root.a + 1px;
  |                          ------------- 'b' is part of the binding loop reported for 'a' at line 4
```

Break the loop by deciding which side owns the size: give the child a fixed or `preferred` size, or size the parent from a number the child does not read.

## Windows

Every window instance is a Wayland surface with its own renderer state and its own copy of every global. A hidden window gives its GPU state back and keeps its tree, so several windows are fine: give each thing you show its own window, and do not multiplex panels in one host window to save memory. A `per-output` window multiplies by the number of outputs, and a window that starts hidden costs its tree from the start whether or not it is ever shown. A settings window of 700 items and 3 600 bindings added 14 MB of heap to the compile and, hidden, 6 MB of heap and 4 MB of RSS more. `atria check --stats` reports the number for each window of a config.

- Use `pointer-input: PointerInput.regions` with `InputRegion` elements to let clicks through a large transparent window.
- Make a rarely used panel `starts-hidden: true` rather than always shown, and think twice about a window that exists only for a rare feature.
- A hidden window's `changed` handlers and bindings run on every update: [guard them](services.md#demand-only-while-shown).
- A window with `key-navigation` costs nothing while no key is pressed. A press walks the window's elements once.
- **A large panel can exist only while shown:** `if Surface.shown: Panel { }` drops its tree while the window is hidden. A `visible: false` panel stays in the tree, and every frame of the window walks it: two side panels that became `if` took a popout's 20 s from 0.98 G to 0.30 G instructions.

## Popups

A `PopupWindow` is a surface that is created each time it opens, with a small one-time cost the first time one opens. That is fine for a menu a user opens a few times an hour. Do not use a popup for something on screen all day, and keep its content cheap, since it is rebuilt on every open. What a popup reads counts while it is open and drops when it closes.

## Images and icons

`Icons.icon(name, size)`, `Icons.app-icon(app-id, size)` and `Icons.notification-icon(…)` are queries: the image is empty until it arrives, decoded away from the UI thread, and the binding runs again by itself when it does. Request the size you draw: an icon looked up at 16 px and drawn at 16 px is crisp up to twice that.

`Images.cover(path, width, height)` and `Images.contain(path, width, height)` load a PNG or JPEG from a file (an absolute path or `~/`, never a URL) at the size you request, off the UI thread and one decode at a time. Request what you draw: a picture costs its full size twice, as pixels (4 bytes a pixel, 33 MB for a 4K output) and as a texture, and the renderer and the allocator keep more than the pixels while it is shown. A full-screen wallpaper on large outputs costs the most memory of any single picture ([a wallpaper](../how-to/wallpaper.md)). A picture that is mostly transparent is cropped: [transparent pictures](frames.md#transparent-pictures).

## Start-up

The config compiles at every start. The shell shows the bar first and compiles the rest after its first frame when `shell.slint` only re-exports its windows, one `export { Name } from "file.slint";` per file, and the windows that wait set `starts-hidden: true`, bind `shown-while`, or inherit `Logic`, in their own component (not through a base component or a binding). Then only the files the always-shown windows import are compiled before the first frame. A lock window is never deferred, and a config that defines its windows in `shell.slint` itself compiles everything first. [`examples/features/startup`](../../../examples/features/startup/shell.slint) is the layout ([decision 0022](../../decisions/0022-compile-pipeline.md)).
