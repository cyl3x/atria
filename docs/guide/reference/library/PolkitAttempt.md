# PolkitAttempt

A struct of the `@atria` library, declared in `polkit.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { PolkitAttempt } from "@atria/polkit.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`PolkitFailure`](PolkitFailure.md) | Why it failed, while `status` is `failed`. |
