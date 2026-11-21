# OutputStatus

An enum of the `@atria` library, declared in `outputs.slint`.

Whether changes to the outputs are in effect and wait to be confirmed, or were taken back.

```slint
import { OutputStatus } from "@atria/outputs.slint";
```

## Values

- `idle`: No change waits for a confirmation.
- `confirming`: The changes are in effect and revert unless `confirm` is called in time; `confirm-timeout` is the time `apply` gave.
- `reverted`: The changes were taken back, because they weren't confirmed in time or `revert` was called, and the outputs are as they were. It stays until the next `apply`.
