# IdleInhibitorSource

An enum of the `@atria` library, declared in `idle.slint`.

Where an inhibitor comes from.

```slint
import { IdleInhibitorSource } from "@atria/idle.slint";
```

## Values

- `screen-saver`: A program called `org.freedesktop.ScreenSaver.Inhibit`, which browsers and players do while a video plays.
- `logind`: logind holds an inhibitor lock for `idle` for this user's account, root or a system service. Another account's lock isn't listed.
