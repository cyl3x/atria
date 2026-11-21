# An OSD

The volume or the brightness for a moment after it changed, whoever changed it, with no timer and no state of its own.

```slint
import { Layer, LayerWindow, PointerInput, Surface } from "@atria/lib.slint";
import { Audio } from "@atria/audio.slint";
import { Backlight } from "@atria/backlight.slint";

export component Osd inherits LayerWindow {
    namespace: "osd";
    layer: Layer.overlay;
    anchors: { bottom: true };
    starts-hidden: true;
    hide-after: 1500ms;
    linger: 200ms;
    pointer-input: PointerInput.none;
    width: 260px;
    height: 80px;

    property <bool> volume: true;

    callback audio-sink-changed(volume: float, muted: bool);
    audio-sink-changed(volume, muted) => {
        root.volume = true;
        Surface.show();
    }

    callback backlight-screen-changed(id: string, brightness: float);
    backlight-screen-changed(id, brightness) => {
        root.volume = false;
        Surface.show();
    }

    Rectangle {
        height: 56px;
        y: Surface.visible ? 12px : 24px;
        opacity: Surface.visible ? 1 : 0;
        animate y, opacity { duration: root.linger; easing: ease-out; }
        background: #303030;
        border-radius: 9pt;
        Text {
            color: white;
            text: root.volume
                ? (Audio.sink.muted ? @tr("muted") : @tr("volume {} %", round(Audio.sink.volume * 100)))
                : @tr("brightness {} %", round(Backlight.screen.brightness * 100));
        }
    }
}
```

- **Events are callbacks of the window** named `<global>-<event>`; [the events page](../reference/library/events.md) lists them with their arguments. The handler shows the window, and [`event-unknown`](../lints.md#event-unknown) and [`event-signature`](../lints.md#event-signature) check the name and the argument types.
- **`hide-after`** hides the window again that long after the last show, so another change within the time restarts the countdown. `starts-hidden: true` keeps it hidden until the first event. `linger` plays the fade-out.
- **`pointer-input: PointerInput.none`** lets clicks through to what is under it.
- **A hidden window shows the latest state** of every service it reads, so the OSD needs nothing when it opens.
- **On the output with the focus.** A `per-output` OSD shows on the output with the focus only: the event reaches one instance ([where the handler runs](../window-behaviour.md#showing-a-window-on-an-event)). For every output, handle the event in a [`Logic`](logic-without-a-window.md) window and call `Shell.show`.

Reference: [`Audio`](../reference/library/Audio.md), [`Backlight`](../reference/library/Backlight.md).
