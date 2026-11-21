# ExecAttempt

A struct of the `@atria` library, declared in `exec.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { ExecAttempt } from "@atria/exec.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`ExecFailure`](ExecFailure.md) | Why it failed, while `status` is `failed`. |
