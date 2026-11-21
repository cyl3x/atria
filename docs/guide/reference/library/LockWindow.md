# LockWindow

A component of the `@atria` library, declared in `window.slint`.

A window of the shell shown while the session is locked: the output's lock surface, which the
compositor sizes to the whole output. The runtime makes one on every output when the session
locks (`Lock.lock()`, `loginctl lock-session`), follows outputs as they come and go, and takes
them down when one of `Lock`'s authentication methods succeeds; nothing else unlocks. A config
that imports `Lock` declares one, and a lock is refused without it: the compositor shows
nothing but these windows while locked.

It takes the keyboard and pointer as the compositor gives them, and has no placement; the config
sets its `background`, which stays opaque by default (black): a transparent lock window would
show the compositor's colour for an unpainted lock, and a config binds its content to `Lock` and
`Screen.name`. A `PopupWindow` in it is drawn inside the window.

```slint
import { LockWindow } from "@atria/lib.slint";
```

Inherits `Window`.
