# MediaTrack

A struct of the `@atria` library, declared in `media.slint`.

The track a player is on. A field the player doesn't send is empty.

```slint
import { MediaTrack } from "@atria/media.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | What `Media.set-position` takes to know the track; empty without a track, an object path never being empty. |
| `title` | `string` | The track's title. |
| `artists` | \[`string`\] | The track's artists. |
| `album` | `string` | The track's album. |
| `has-length` | `bool` | Whether `length` is known: it is meaningful only while this is true. |
| `length` | `duration` | How long it is; meaningful while `has-length` (a stream has none). |
| `art-url` | `string` | Its album art, as the player sends it: usually `file://` or `https://`; empty for a file of a player that is sandboxed or can't be checked. |
| `art` | `image` | Its album art, loaded from the file a `file://` `art-url` names; empty while it loads, for another scheme, for a player that is sandboxed or can't be checked, and when the file isn't a picture the shell reads. |
| `url` | `string` | Where the media is. |
