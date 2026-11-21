# CaptureAttempt

A struct of the `@atria` library, declared in `capture.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { CaptureAttempt } from "@atria/capture.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`CaptureFailure`](CaptureFailure.md) | Why it failed, while `status` is `failed`. |
