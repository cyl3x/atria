# MediaPlaybackStatus

An enum of the `@atria` library, declared in `media.slint`.

Whether a player plays. An unknown status counts as stopped.

```slint
import { MediaPlaybackStatus } from "@atria/media.slint";
```

## Values

- `playing`: Playing.
- `paused`: Paused, where it would resume.
- `stopped`: Stopped, or the player doesn't say.
