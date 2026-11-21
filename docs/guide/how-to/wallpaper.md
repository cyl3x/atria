# A wallpaper

A picture on the background layer of every output, with a fade when it changes.

```slint
import { ExclusiveZone, Layer, LayerWindow, Screen } from "@atria/lib.slint";
import { Images } from "@atria/images.slint";

export global Settings {
    in property <string> wallpaper: "~/Pictures/wallpaper.jpg";
}

// the picture before the last change, kept under the new one while it loads
export global State {
    in-out property <string> chosen;
    in-out property <string> before;
    // counts the changes, so that a window can tell which `before` it has finished with
    in-out property <int> change;
}

export component Wallpaper inherits LayerWindow {
    namespace: "wallpaper";
    per-output: true;
    layer: Layer.background;
    anchors: { top: true, bottom: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.ignore;
    background: #1d2021;

    property <string> path: State.chosen != "" ? State.chosen : Settings.wallpaper;

    // `atria msg call set-wallpaper ~/Pictures/other.png`
    callback set-wallpaper(file: string);
    set-wallpaper(file) => {
        State.before = root.path;
        State.chosen = file;
        State.change += 1;
    }

    // the change whose old picture this window has let go
    property <int> settled;
    // runs only from the moment the new picture has loaded until its fade has ended
    Timer {
        running: root.settled != State.change && fresh.source.width > 0;
        interval: 400ms;
        triggered => { root.settled = State.change; }
    }

    Image {
        source: Images.cover(root.settled == State.change ? "" : State.before, Screen.width, Screen.height);
        image-fit: fill;
        width: 100%;
        height: 100%;
    }
    // empty until its file has loaded: its opacity then rises from 0 over the old picture
    fresh := Image {
        source: Images.cover(root.path, Screen.width, Screen.height);
        image-fit: fill;
        width: 100%;
        height: 100%;
        opacity: self.source.width > 0 ? 1 : 0;
        animate opacity { duration: 400ms; }
    }
}
```

- **`Layer.background`** with all four anchors and `ExclusiveZone.ignore` fills the output below everything, without reserving space.
- **`Images.cover(path, width, height)`** is the picture scaled to cover a box, its centre kept; `Images.contain(path, width, height)` fits inside it (avatars, album art). A path is absolute or starts with `~/`; PNG and JPEG are read, a JPEG turned upright by its orientation tag, and read again when the file changes while a window asks for it.
- **Sizes are lengths:** `Screen.width` and `Screen.height` are logical, and the picture has that many times the output's scale in pixels. A size outside 1 to 8192, a URL, a relative path or a file that is too large gives no picture.
- **A query is empty until it loads,** so the image's `source.width` is 0 and a binding on it starts the fade without a timer. The new picture covers the old one, which stays in `State` as `before` until this window's new picture has loaded and faded in: then the window stops asking for the old one and its memory is freed (a picture is 4 bytes a pixel). The timer runs only during a change.
- **The path** is a [setting](theme.md) and a [shared state](shared-state.md) for the choice made at run time; a handler changes it ([a key binding](key-binding.md)).
- **A hidden or powered-off output** draws nothing, and the pictures are dropped when no window queries.

Reference: [`Images`](../reference/library/Images.md), [`Screen`](../reference/library/Screen.md).
