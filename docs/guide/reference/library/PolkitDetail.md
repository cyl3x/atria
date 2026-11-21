# PolkitDetail

A struct of the `@atria` library, declared in `polkit.slint`.

A fact about the request that polkit or the requesting program gave.

```slint
import { PolkitDetail } from "@atria/polkit.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `key` | `string` | The key, such as `polkit.message` or `command_line`. |
| `value` | `string` | Its value. |
