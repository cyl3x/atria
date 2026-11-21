# OutputAttempt

A struct of the `@atria` library, declared in `outputs.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { OutputAttempt } from "@atria/outputs.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`OutputFailure`](OutputFailure.md) | Why it failed, while `status` is `failed`. |
