# PolkitPhase

An enum of the `@atria` library, declared in `polkit.slint`.

Where the request being answered stands.

```slint
import { PolkitPhase } from "@atria/polkit.slint";
```

## Values

- `starting`: The helper is starting, or PAM hasn't asked yet.
- `prompt`: PAM asks `prompt`; `answer` answers it.
- `checking`: An answer was sent and PAM checks it, which takes seconds after a refusal.
- `failed`: The helper ended without a verdict on an answer, for instance for a locked account: the first of `notices` says what it reported. Only `cancel` or another identity ends the request.
