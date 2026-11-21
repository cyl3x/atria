# NetworkAttempt

A struct of the `@atria` library, declared in `network.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { NetworkAttempt } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`NetworkFailure`](NetworkFailure.md) | Why it failed, while `status` is `failed`. |
