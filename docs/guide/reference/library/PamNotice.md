# PamNotice

A struct of the `@atria` library, declared in `pam.slint`.

Something a PAM module said that needs no answer.

```slint
import { PamNotice } from "@atria/lib.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `error` | `bool` | Whether it reports a problem, such as a locked account, rather than what to do next. |
| `text` | `string` | The message, in the language the module chose, such as `Place your finger on the reader`. |
