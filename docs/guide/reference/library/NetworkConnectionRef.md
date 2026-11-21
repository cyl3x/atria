# NetworkConnectionRef

A struct of the `@atria` library, declared in `network.slint`.

A connection, by UUID and name.

```slint
import { NetworkConnectionRef } from "@atria/network.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Its UUID, which the actions take. |
| `name` | `string` | Its name, such as the network's name or `Wired connection 1`. |
