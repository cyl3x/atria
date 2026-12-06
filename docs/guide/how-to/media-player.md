# The active player and its position

The track, the buttons and a position bar of the player that is playing.

```slint
import { LayerWindow, Marquee, SliderArea } from "@atria/lib.slint";
import { Media, MediaPlaybackStatus } from "@atria/media.slint";

export component Player inherits LayerWindow {
    namespace: "player";
    starts-hidden: true;
    background: #303030;
    width: 300px;
    height: 120px;

    // the active player is the one that started playing last, else the first
    if !Media.has-active: Text { text: @tr("nothing playing"); color: gray; }
    if Media.has-active: VerticalLayout {
        padding: 6pt;
        // a title wider than the window scrolls back and forth, one that fits stays put
        Marquee { Text { text: Media.active.track.title; color: white; } }
        Text { text: Media.active.track.album; color: #bbbbbb; overflow: elide; }
        Text {
            text: Media.active.status == MediaPlaybackStatus.playing ? "pause" : "play";
            color: white;
            TouchArea { clicked => { Media.set-status(Media.active.id, Media.active.status == MediaPlaybackStatus.playing ? MediaPlaybackStatus.paused : MediaPlaybackStatus.playing); } }
        }
        // `position` moves once a second while this window shows it, with no timer of its own
        slider := SliderArea {
            height: 12px;
            value: Media.active.track.has-length ? Media.position / Media.active.track.length : 0;
            enabled: Media.active.can.seek;
            moved(value) => { Media.set-position(Media.active.id, Media.active.track.id, Media.active.track.length * value); }
            Rectangle { background: #505050; }
            Rectangle { width: parent.width * slider.shown-value; background: #83a598; }
        }
    }
}
```

- **`Media.active`** is the player that started playing last, else one that is paused, meaningful while `Media.has-active`; `Media.players` is every player, the active one first. A player has an `identity`, a `status` (`playing`, `paused`, `stopped`), a `track` (`title`, `artists`, `album`, `length` while `has-length`, `art`) and `can`, the capabilities it offers (`seek`, `next`, …).
- **Actions take the player id:** `set-status(player-id, status)` (play, pause or stop to reach the status; nothing when the player is there), `next`, `previous`, `seek(player-id, offset)`, `set-position(player-id, track-id, position)` (the track id guards against a track change), `set-volume`, `set-loop-status`, `set-shuffle` and `raise` (opens the player's window).
- **Position** without a timer in the config: players do not announce it as it moves, so the service computes where the active player is from where it last read it. `Media.position` moves once a second while a window reads it; `Media.position-every(interval)` queries another rate, and `Media.position-of(player-id)` is the position of one player, for a list of players (a query per row).
- **Cover art** is `track.art`, an image the service decoded; a URL is never loaded by the config. A picture from a file is `Images.contain(path, width, height)` ([a wallpaper](wallpaper.md) has `Images`).
- **A slider that cannot seek** is `enabled: false` ([a slider](slider.md)).

Reference: [`Media`](../reference/library/Media.md).
