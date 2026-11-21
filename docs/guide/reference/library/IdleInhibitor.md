# IdleInhibitor

A struct of the `@atria` library, declared in `idleinhibitors.slint`.

Something that keeps the session from idling.

```slint
import { IdleInhibitor } from "@atria/idleinhibitors.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `application` | `string` | Who asked: the `application` of `Inhibit`, or the `who` of the logind lock. Cut to 200 characters. |
| `reason` | `string` | Why: the `reason` of `Inhibit`, or the `why` of the logind lock. Cut to 200 characters. |
| `source` | [`IdleInhibitorSource`](IdleInhibitorSource.md) | Which interface it came through. |
