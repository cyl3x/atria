# A microphone, camera and screen indicator

Who records, films or shares the screen right now.

```slint
import { LayerWindow, Lists } from "@atria/lib.slint";
import { Privacy, PrivacyKind } from "@atria/privacy.slint";

export component Indicators inherits LayerWindow {
    namespace: "privacy";
    anchors: { top: true, right: true };
    background: #202020;

    HorizontalLayout {
        spacing: 6px;
        // one dot per kind, shown while something uses it, and who uses it
        if Lists.count-privacy-use(Privacy.uses, [Lists.equals("kind", "microphone")]) > 0: Rectangle {
            width: 12px;
            height: 12px;
            border-radius: 6px;
            background: orange;
        }
        if Lists.count-privacy-use(Privacy.uses, [Lists.equals("kind", "camera")]) > 0: Rectangle {
            width: 12px;
            height: 12px;
            border-radius: 6px;
            background: green;
        }
        for use in Privacy.uses: Text {
            text: use.kind == PrivacyKind.screen ? @tr("{} shares the screen", use.app) : use.app;
            color: white;
        }
    }
}
```

- **`Privacy.uses`** lists the applications capturing a microphone, a camera or a screen, from PipeWire: a `kind` (`microphone`, `camera`, `screen`), the application's `app` name and `app-id`, the `device`, and `start` (a moment, as `Clock.now`). A capture counts while a stream is linked to a source, so a paused stream still shows.
- **Counting by kind** is [`Lists.count-privacy-use`](../lists.md) with `Lists.equals("kind", "camera")`; the dots need no list of their own.
- **What it cannot show:** a program that reads the screen or the camera without PipeWire (`grim`, `wf-recorder`, a program that opens `/dev/video0` itself), and anything while PipeWire is absent (`Privacy.available`).
- **Names.** For a program that speaks the PulseAudio protocol `app` is its own name and `app-id` its name in lower case; for an icon use `Icons.app-icon(app-id, size)`.
- **It costs** nothing beyond the audio service, and nothing is switched on or off for it.

Reference: [`Privacy`](../reference/library/Privacy.md).
