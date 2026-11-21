# PolkitNotice

A struct of the `@atria` library, declared in `polkit.slint`.

Something PAM said during the request that needs no answer.

```slint
import { PolkitNotice } from "@atria/polkit.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `error` | `bool` | Whether it reports a problem rather than what to do next. |
| `text` | `string` | The message, such as `Place your finger on the reader`. |
