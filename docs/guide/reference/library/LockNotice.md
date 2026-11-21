# LockNotice

A struct of the `@atria` library, declared in `lock.slint`.

Something a PAM module said during an attempt that needs no answer.

```slint
import { LockNotice } from "@atria/lock.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `error` | `bool` | Whether it reports a problem, such as a locked account, rather than what to do next. |
| `text` | `string` | The message, one line of at most 200 characters, in the language the module chose. |
