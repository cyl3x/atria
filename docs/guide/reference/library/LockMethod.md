# LockMethod

A struct of the `@atria` library, declared in `lock.slint`.

One passive authentication method, such as a fingerprint reader.

```slint
import { LockMethod } from "@atria/lock.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The method's name, as `settings.toml` gives it. |
| `label` | `string` | What to call it on screen. |
| `state` | [`LockMethodState`](LockMethodState.md) | Where it stands. |
| `has-message` | `bool` | Whether the method has a message. |
| `message` | [`PamNotice`](PamNotice.md) | Its last PAM message, such as "place your finger on the reader", one line of at most 200 characters; kept while the method is `paused`, cleared when its next conversation starts and when the lock ends. |
