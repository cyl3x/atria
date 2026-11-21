# PrivacyUse

A struct of the `@atria` library, declared in `privacy.slint`.

An application using a microphone, a camera or a screen capture.

```slint
import { PrivacyUse } from "@atria/privacy.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The capture stream's node, as a string: it stays while the stream exists, and is the `id` of the `AudioStream` of a microphone capture. |
| `kind` | [`PrivacyKind`](PrivacyKind.md) | What is captured. |
| `app` | `string` | The application's name, such as `Firefox`: what receives the capture, so a shared screen names the application it is shared with, never the portal. |
| `app-id` | `string` | What `Icons.app-icon` takes to find the application's icon: its Flatpak application id when it runs in a sandbox, else its name in lower case. Never empty; an id with no desktop entry gets `Icons.app-icon`'s fallback glyph. |
| `device` | `string` | The source's description, such as `Built-in Microphone`; empty for a screen. |
| `start` | `float` | When the capture began, as seconds since the Unix epoch (as `Clock.now`): the moment the service first saw the stream linked, which for a capture already running when the service started, or restarted, is that start. |
