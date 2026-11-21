# Privacy

A global of the `@atria` library, declared in `privacy.slint`.

The applications capturing a microphone, a camera or a screen right now, from the audio service
on PipeWire. It costs nothing beyond that service, and nothing is switched on or off for it.

A capture counts while a capture stream is linked to a source, so a stream that is paused still
shows. It can't show a program that reads the screen or the camera without PipeWire (`grim`,
`wf-recorder`, a program that opens `/dev/video0` itself), and nothing while PipeWire is absent.
For a program that talks the `PulseAudio` protocol, `app` is its own name, and `app-id` its name
in lower case.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches PipeWire; `uses` is empty while it doesn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `uses` | `in` | \[[`PrivacyUse`](PrivacyUse.md)\] | The captures in use, oldest first; a row's `id` stays while its stream exists. A config asks `Lists` for what it needs, such as any camera. The capture side of a loopback, a filter chain or an echo canceller is no row while an application records the source it feeds: that application is the use, with the device it records from. |

## Use

```slint
import { Privacy } from "@atria/privacy.slint";
```

Shown in `examples/features/privacy`, `examples/cytria`, `examples/gnotria`.

How-to: [A microphone, camera and screen indicator](../../how-to/privacy-indicator.md).
