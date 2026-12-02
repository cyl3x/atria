# A screen-share chooser

A picker with a live picture of every output and window that answers xdg-desktop-portal-wlr.

```slint
import { Armed, Ipc, KeyboardFocus, Layer, LayerWindow, Surface } from "@atria/lib.slint";
import { Capture, CaptureKind } from "@atria/capture.slint";
import { Outputs } from "@atria/outputs.slint";

export component Chooser inherits LayerWindow {
    namespace: "chooser";
    layer: Layer.overlay;
    keyboard-focus: KeyboardFocus.exclusive;
    starts-hidden: true;
    escape-hides: true;
    background: #202020;
    width: 720px;
    height: 400px;

    // the consent: ignores keys and clicks until half a second after its first frame
    armed := Armed { key: "\{root.call}"; }

    // 0 while no call waits
    property <int> call;

    // `atria msg call screencast-chooser`: what xdg-desktop-portal-wlr's `chooser_cmd` runs
    callback screencast-chooser() -> string;
    screencast-chooser => {
        // a second request while one is open declines the first
        root.answer("");
        root.call = Ipc.defer();
        if root.call != 0 { Surface.show(); }
        return "";
    }

    // a dismissed chooser declines
    callback hidden();
    hidden => {
        if root.call != 0 {
            Ipc.reply(root.call, "");
            root.call = 0;
        }
    }

    function answer(choice: string) {
        if root.call != 0 {
            Ipc.reply(root.call, choice);
            root.call = 0;
        }
        Surface.hide();
    }

    HorizontalLayout {
        padding: 6pt;
        spacing: 6pt;
        alignment: start;
        for output in Outputs.outputs: Rectangle {
            width: 160pt;
            // nothing is selected, and nothing is captured until the window shows
            Image { source: Capture.preview-every({ kind: CaptureKind.output, id: output.id }, 160pt, 90pt, 500ms); }
            Text { y: 90pt; text: output.id; color: white; }
            TouchArea { clicked => { if armed.armed { root.answer("Monitor: " + output.id); } } }
        }
        for window in Capture.windows: Rectangle {
            width: 160pt;
            Image { source: Capture.preview({ kind: CaptureKind.toplevel, id: window.id }, 160pt, 90pt); }
            Text { y: 90pt; text: window.title; color: white; overflow: elide; }
            TouchArea { clicked => { if armed.armed { root.answer("Window: " + window.id); } } }
        }
    }
}
```

xdpw's own configuration points it at the shell:

```ini
[screencast]
chooser_type=simple
chooser_cmd=atria msg call screencast-chooser
```

- **The contract.** xdpw runs `chooser_cmd`, waits for it to exit, and reads one line of stdout: `Monitor: <output name>` or `Window: <Capture.windows id>`. Empty output, or anything else, declines the share. With no shell running `atria msg` exits 3 with nothing on stdout, which declines too.
- **The handler defers.** `Ipc.defer()` keeps the call open without a time limit until `Ipc.reply(id, line)`. Reply with an empty line on Escape, and when the window hides without an answer (`hidden()`). A second request while one is open declines the first.
- **Previews are queries.** `Capture.preview(target, width, height)` is a picture taken once when first asked for and scaled to fit the box; `Capture.preview-every(target, width, height, interval)` takes it again once per interval while asked. A query returns the empty image until the first frame arrives. Previews stop when the window hides. A window target takes the `id` of a window of `Capture.windows` or `Compositor.windows`.
- **Consent.** The chooser is the only consent for the share, so it opens with nothing selected and ignores keys and clicks until [`Armed`](consent.md) says half a second has passed since its first frame, restarting for each request (`key` is the call id).
- **Without previews** (`Capture.available` false) `Capture.windows` is empty too, so a chooser shows the outputs' names only.
- **Which windows.** `Capture.windows` lists the windows a capture can target: none while `Capture.windows-supported` is false, and none whose compositor gives no `ext-foreign-toplevel-list` identifier.

Reference: [`Capture`](../reference/library/Capture.md), [`Outputs`](../reference/library/Outputs.md).
