# A mixer

The default devices, and a volume and mute for every device and application stream.

```slint
import { LayerWindow, Lists, SliderArea } from "@atria/lib.slint";
import { Audio } from "@atria/audio.slint";
import { ListView } from "std-widgets.slint";

component Row inherits Rectangle {
    in property <string> name;
    in property <string> id;
    in property <float> volume;
    in property <bool> muted;
    in property <bool> is-default;
    height: 28px;
    HorizontalLayout {
        spacing: 6px;
        Text { text: root.name; color: root.is-default ? yellow : white; width: 120px; overflow: elide; }
        Text {
            text: root.muted ? "muted" : "on";
            color: white;
            TouchArea { clicked => { Audio.set-muted(root.id, !root.muted); } }
        }
        slider := SliderArea {
            value: root.volume;
            // a volume goes to 150 %
            maximum: 1.5;
            horizontal-stretch: 1;
            moved(value) => { Audio.set-volume(root.id, value); }
            Rectangle { background: #505050; }
            Rectangle { width: parent.width * slider.shown-value / slider.maximum; background: #83a598; }
        }
    }
}

export component Mixer inherits LayerWindow {
    namespace: "mixer";
    starts-hidden: true;
    escape-hides: true;
    background: #303030;
    width: 360px;
    height: 320px;

    VerticalLayout {
        // the speakers, then the application streams
        for index in Lists.filter-audio-device(Audio.devices, [Lists.equals("direction", "output")]): Row {
            name: Audio.devices[index].description;
            id: Audio.devices[index].id;
            volume: Audio.devices[index].volume;
            muted: Audio.devices[index].muted;
            is-default: Audio.devices[index].default;
        }
        ListView {
            for stream in Audio.streams: Row {
                name: stream.app;
                id: stream.id;
                volume: stream.volume;
                muted: stream.muted;
            }
        }
    }
}
```

- **Devices and streams.** `Audio.devices` has an `id`, `direction` (`output` or `input`), `description`, `volume`, `muted`, `default`, `kind` and `bus`; `Audio.streams` has an `app`, `media`, `volume` and `muted`. `Audio.sink` and `Audio.source` are the default output and input with the same fields, while `has-sink` and `has-source`.
- **Actions take the node's id** and absolute values: `Audio.set-volume(node-id, volume)`, `Audio.set-muted(node-id, muted)`, `Audio.set-default(device-id)`. A volume is a share from 0 to 1.5.
- **`SliderArea`** is the pointer, wheel and accessible increment and decrement over a value bound to the service; `moved(value)` is what the person asked for in 0 to `maximum`. It never assigns `value`: the bound property changes when the service answers, and `shown-value` follows the pointer while dragging so the drawing does not lag. See [a slider](slider.md).
- **Filtering** by direction is [`Lists`](../lists.md): `Lists.filter-audio-device(Audio.devices, [Lists.equals("direction", "output")])` returns the indices, so the rows stay where they are.
- **Profiles** of a card (a headset's A2DP and headset modes) are `AudioProfiles.cards` and `AudioProfiles.set-profile(card-id, profile-id)`.
- **Volume key feedback** is an event: [an OSD](osd.md).

Reference: [`Audio`](../reference/library/Audio.md), [`AudioProfiles`](../reference/library/AudioProfiles.md).
