# AudioProfiles

A global of the `@atria` library, declared in `audioprofiles.slint`.

The profiles of the sound cards, such as a Bluetooth headset's A2DP and headset (HFP) profiles,
from the audio service on PipeWire.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches PipeWire; the rest is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `cards` | `in` | \[[`AudioProfileCard`](AudioProfileCard.md)\] | The sound cards that list profiles: Bluetooth cards first, then by description and id; the ids stay put.<br><br>Kept current only while a counting window reads it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback set-profile(card-id: string, profile-id: string)` | setter on `card-id` | Makes the profile `profile-id` the profile of the card `card-id`, and PipeWire's session manager remembers it, as `pavucontrol` does; `cards` follows once PipeWire has made the change. A card or profile `cards` doesn't list is ignored. |

## Use

```slint
import { AudioProfiles } from "@atria/audioprofiles.slint";
```

Shown in `examples/features/audio-profiles`.

How-to: [A mixer](../../how-to/mixer.md).
