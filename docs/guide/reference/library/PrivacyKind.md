# PrivacyKind

An enum of the `@atria` library, declared in `privacy.slint`.

The kind of source an application captures from.

```slint
import { PrivacyKind } from "@atria/privacy.slint";
```

## Values

- `microphone`: A source of audio: a microphone, or any other audio source (not a sink's monitor).
- `camera`: A video source that belongs to a device (it has a `device.id`): a camera.
- `screen`: A video source a client made, such as the one xdg-desktop-portal-wlr offers for a shared screen.
