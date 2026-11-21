# PolkitIdentity

A struct of the `@atria` library, declared in `polkit.slint`.

A user who may authenticate the request.

```slint
import { PolkitIdentity } from "@atria/polkit.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The login name `select-identity` takes. |
| `name` | `string` | The name to show: the account's full name, or its login name. |
