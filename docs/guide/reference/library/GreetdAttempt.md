# GreetdAttempt

A struct of the `@atria` library, declared in `greetd.slint`.

How the latest call of an action on a target went. `failure` is meaningful while `status` is
`failed`.

```slint
import { GreetdAttempt } from "@atria/greetd.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `status` | [`AttemptStatus`](AttemptStatus.md) | Where the attempt is. |
| `failure` | [`GreetdFailure`](GreetdFailure.md) | Why it failed, while `status` is `failed`. |
