# AudioPort

A struct of the `@atria` library, declared in `audio.slint`.

One of a sink's or source's ports, such as headphones or speakers: a route of its sound card
that can serve it.

```slint
import { AudioPort } from "@atria/audio.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The route's name, such as `analog-output-headphones`, which `Audio.set-port` takes. |
| `description` | `string` | Such as `Headphones`; the name when PipeWire gives none. |
| `unplugged` | `bool` | Whether the port says it's unplugged. |
| `active` | `bool` | Whether it is the port in use. |
