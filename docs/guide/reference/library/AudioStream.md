# AudioStream

A struct of the `@atria` library, declared in `audio.slint`.

An application playing or recording.

```slint
import { AudioStream } from "@atria/audio.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Its `object.serial` as a string, which `Audio.set-volume` and `set-muted` take; its node's id for a node without one. |
| `direction` | [`AudioDirection`](AudioDirection.md) | Whether it plays or records. |
| `app` | `string` | The application's name, else the stream's. |
| `media` | `string` | What it plays, such as a track's title; empty when it doesn't say. |
| `known` | `bool` | Whether `volume` and `muted` are known. |
| `volume` | `float` | A fraction, as `AudioDevice.volume`; 0 while `known` is false. |
| `muted` | `bool` | Whether it is muted. |
