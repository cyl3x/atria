# SessionInhibitor

A struct of the `@atria` library, declared in `session.slint`.

A program that holds a block lock on an action, as the confirm step of a power menu names it.

```slint
import { SessionInhibitor } from "@atria/session.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `application` | `string` | Who holds the lock: the `who` of the logind lock. Cut to 200 characters. |
| `reason` | `string` | Why: the `why` of the logind lock. Cut to 200 characters. |
