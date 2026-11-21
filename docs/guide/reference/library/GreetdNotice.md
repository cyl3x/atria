# GreetdNotice

A struct of the `@atria` library, declared in `greetd.slint`.

Something PAM said during the login that needs no answer.

```slint
import { GreetdNotice } from "@atria/greetd.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `error` | `bool` | Whether it reports a problem, such as a locked account, rather than what to do next. |
| `text` | `string` | The message. |
