# ServiceAvailability

An enum of the `@atria` library, declared in `availability.slint`.

What a global's `availability` says: `available`, or the reason the service doesn't reach
its backend. `available` is true exactly for the first value.

An attempt's failure says it in the words of one call: `unavailable` for a call that meets a
service that isn't available, whatever the reason here, and `not-allowed` for a call the
backend refused, which `no-permission` is for the service as a whole.

```slint
import { ServiceAvailability } from "@atria/lib.slint";
```

## Values

- `available`: The service reaches its backend.
- `starting`: The service is connecting to its backend, at the first start and at every restart, or the backend hasn't said yet whether it can do what the global needs.
- `restarting`: The run failed and is restarted after a backoff.
- `not-running`: The backend isn't there; the service starts again when it appears.
- `no-permission`: The backend refused access.
- `in-use`: Something else holds what the service needs alone, such as the session's one authentication agent; the service starts again when it is let go.
- `not-configured`: The machine lacks something the service needs and that someone must set up, such as the lock's PAM service; the service starts again when it appears.
- `not-supported`: The backend works but lacks what the global needs, such as a compositor without the protocol.
