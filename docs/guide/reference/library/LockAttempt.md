# LockAttempt

A struct of the `@atria` library, declared in `lock.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { LockAttempt } from "@atria/lock.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`LockFailure`](LockFailure.md) | Why it failed, while `status` is `failed`. |
