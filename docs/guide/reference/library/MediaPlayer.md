# MediaPlayer

A struct of the `@atria` library, declared in `media.slint`.

A media player, such as a music player or a browser tab playing a video.

```slint
import { MediaPlayer } from "@atria/media.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Its bus name, such as `org.mpris.MediaPlayer2.spotify`, which the actions take; stable while the player is on the bus. |
| `app` | `string` | The application, such as `firefox`: the same for every instance of it, and a fallback for its icon when `desktop-entry` is empty. |
| `identity` | `string` | What to call it, such as `Mozilla Firefox`; empty when it doesn't say. |
| `desktop-entry` | `string` | Its desktop entry, such as `firefox`: the key to its icon. Empty when it doesn't say. |
| `status` | [`MediaPlaybackStatus`](MediaPlaybackStatus.md) | Whether it plays, is paused or is stopped. |
| `has-loop-status` | `bool` | Whether `loop-status` is known: it is meaningful only while this is true. |
| `loop-status` | [`MediaLoopStatus`](MediaLoopStatus.md) | How it repeats; meaningful while `has-loop-status` (it supports repeating). |
| `has-shuffle` | `bool` | Whether `shuffle` is known: it is meaningful only while this is true. |
| `shuffle` | `bool` | Whether it plays in random order; meaningful while `has-shuffle` (it supports that). |
| `has-volume` | `bool` | Whether `volume` is known: it is meaningful only while this is true. |
| `volume` | `float` | Its own volume, 0 silent and 1 full; meaningful while `has-volume`. |
| `rate` | `float` | How fast it plays, 1 at normal speed. |
| `can` | [`MediaCapabilities`](MediaCapabilities.md) | What it can be told to do. |
| `track` | [`MediaTrack`](MediaTrack.md) | The track it is on. |
| `reports-position` | `bool` | Whether it reports where in the track it is: `Media.position-of(id)` has an answer. It doesn't while the player plays no track or doesn't say. |
