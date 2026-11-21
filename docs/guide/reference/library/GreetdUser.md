# GreetdUser

A struct of the `@atria` library, declared in `greetd.slint`.

A user to log in as.

```slint
import { GreetdUser } from "@atria/greetd.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | The login name `login` takes. |
| `name` | `string` | The name to show: the account's full name, or its login name. |
| `has-avatar` | `bool` | Whether the user has a picture. |
| `avatar` | `string` | The user's picture, a file's path for `Images.contain`; empty while `!has-avatar`. |
| `has-last-session-id` | `bool` | Whether this user has a remembered session that is still in `sessions`. A config preselects it when the user is chosen. |
| `last-session-id` | `string` | The `id` of the session this user started last, a login that wasn't started with `remember` false; empty while `!has-last-session-id`. |
