# PinentryAttempt

A struct of the `@atria` library, declared in `pinentry.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { PinentryAttempt } from "@atria/pinentry.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`PinentryFailure`](PinentryFailure.md) | Why it failed, while `status` is `failed`. |
