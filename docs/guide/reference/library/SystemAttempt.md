# SystemAttempt

A struct of the `@atria` library, declared in `system.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { SystemAttempt } from "@atria/system.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`SystemFailure`](SystemFailure.md) | Why it failed, while `status` is `failed`. |
