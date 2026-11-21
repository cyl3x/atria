# MediaCapabilities

A struct of the `@atria` library, declared in `media.slint`.

What a player lets the user do; a player that says nothing allows nothing.

```slint
import { MediaCapabilities } from "@atria/media.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `control` | `bool` | Whether it takes commands at all. |
| `play` | `bool` | Whether it can be told to play. |
| `pause` | `bool` | Whether it can be told to pause. |
| `next` | `bool` | Whether it can skip to the next track. |
| `previous` | `bool` | Whether it can go back to the previous track. |
| `seek` | `bool` | Whether it can jump within the track. |
| `raise` | `bool` | Whether it can bring its window to the front. |
