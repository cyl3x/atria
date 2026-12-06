# Marquee

A component of the `@atria` library, declared in `window.slint`.

Moves its children back and forth inside its own width while they are wider than it, and holds
them still while they fit. It draws nothing itself and clips to the width its layout gives it:
`Marquee { width: 200px; Text { text: Media.active.track.title; } }` in a bar scrolls a long
title and shows a short one as it is.

The content rests `pause` at the start, moves `speed` logical pixels a second until its end is
in view, rests `pause`, and moves back. It moves in steps every 60 ms, so a moving marquee
draws about 16 frames a second; a rest draws none, and content that fits or a hidden window
never starts the timer. Two marquees in one window step out of phase and double its frames,
so give a window one. A change of the content's width or of the window's visibility returns
to the start rest.

```slint
import { Marquee } from "@atria/lib.slint";
```

Inherits `Rectangle`.

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `running` | `in` | `bool` | `true` | Whether the content moves while it is wider. False returns it to the start and keeps it there. |
| `pause` | `in` | `duration` | `2s` | How long the content rests at each end. |
| `speed` | `in` | `float` | `40` | How far the content moves, in logical pixels a second. |
