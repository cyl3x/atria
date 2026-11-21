# AudioProfile

A struct of the `@atria` library, declared in `audioprofiles.slint`.

A profile of a card, as PipeWire lists it.

```slint
import { AudioProfile } from "@atria/audioprofiles.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The profile's name, such as `a2dp-sink`, `headset-head-unit` or `off`, which `AudioProfiles.set-profile` takes. |
| `description` | `string` | Such as `High Fidelity Playback (A2DP Sink)`. |
| `available` | `bool` | Whether PipeWire doesn't say it's unavailable. |
| `active` | `bool` | Whether it is the card's profile now. |
