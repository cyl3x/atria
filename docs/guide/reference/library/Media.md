# Media

A global of the `@atria` library, declared in `media.slint`.

Media players, from the media service on MPRIS: every player on the session bus, its track, and
its controls.

The service follows the players while a counting window reads `players`, `active` or `position`,
and not otherwise. At most 32 players are followed, and 4 per connection.

Players don't announce their position as it moves, so the service computes where the active
player is. `position` is that, as of the last state: it moves once per
`position-every(interval)` (a second unless a binding asks for less) while some player plays,
and stands still otherwise:

```slint
Text { text: round(Media.position / 1s) + " s"; }
```

A bar shows `Media.active` while `Media.has-active`. Stopped players and playerctld's mirror
don't count; the others are in `players`.

Album art is `track.art`, loaded off the UI thread from the local file `track.art-url` names;
remote covers (`https://`) aren't loaded.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the session bus; `players` is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `players` | `in` | \[[`MediaPlayer`](MediaPlayer.md)\] | Every player except playerctld's mirror, the active one first: the one that started playing last, then those that played before, the one that stopped last first, then those never seen playing in the order they appeared. Rows are keyed by `id`.<br><br>Kept current only while a counting window reads it. |
| `has-active` | `in` | `bool` | Whether `active` is known: it is meaningful only while this is true. |
| `active` | `in` | [`MediaPlayer`](MediaPlayer.md) | The player a bar shows: the first of `players` that is playing, else the first that is paused. Meaningful while `has-active`, which it isn't when nothing plays or is paused.<br><br>Kept current only while a counting window reads it. |
| `position` | `in` | `duration` | Where in its track the active player is, 0 without one or without a position it reports; at most the track's length.<br><br>Read every 1 s while a counting window reads it, or at the shortest interval a binding asks with `position-every(interval)`. |

## Queries

| Signature | Description |
|---|---|
| `pure callback position-every(interval: duration) -> duration` | `position`, read at least every `interval` while the window counts, and the same value as the property: every reader sees it at the shortest interval asked. An interval of 0 asks nothing; one under 100 ms reads every 100 ms. |
| `pure callback position-of(player-id: string) -> duration` | Where in its track the player `player-id` is, the `id` of a `Media.players` row; at most the track's length. 0 for a stopped or unknown player.<br><br>The service answers once per second while a binding asks, and not otherwise. `Media.position` is the active player's.<br><br>The answer arrives later: until it does, this returns `0`. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-status(player-id: string, status: MediaPlaybackStatus)` | setter on `player-id` | Plays, pauses or stops the player `player-id`, the `id` of a `Media.players` row, to reach `status`; does nothing when it is there. A player that can't reach the status, as one that can't pause, is left as it is and the failure is logged. |
| `callback next(player-id: string)` | command | Skips the player `player-id` to the next track. |
| `callback previous(player-id: string)` | command | Takes the player `player-id` back to the previous track. |
| `callback set-position(player-id: string, track-id: string, position: duration)` | setter on `player-id` | Jumps the player `player-id` to `position` in the track `track-id`, its `track.id` (empty for none); ignored once the player has moved on to another track. |
| `callback seek(player-id: string, offset: duration)` | command | Jumps the player `player-id` forward by `offset`, back when it is negative. |
| `callback set-volume(player-id: string, volume: float)` | setter on `player-id` | Sets the volume of the player `player-id`, 0 silent and 1 full; below 0 is 0. |
| `callback set-loop-status(player-id: string, loop-status: MediaLoopStatus)` | setter on `player-id` | Sets how the player `player-id` repeats. |
| `callback set-shuffle(player-id: string, shuffle: bool)` | setter on `player-id` | Turns shuffle of the player `player-id` on or off. |
| `callback raise(player-id: string)` | command | Brings the window of the player `player-id` to the front. |

## Use

```slint
import { Media } from "@atria/media.slint";
```

Shown in `examples/features/media`, `examples/cytria`, `examples/gnotria`, `examples/noctria`.

How-to: [The active player and its position](../../how-to/media-player.md).
