# User

A global of the `@atria` library, declared in `user.slint`.

Who runs the shell: the login and the name to show, the picture, and the well-known folders.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `id` | `in` | `string` | The login name. |
| `name` | `in` | `string` | The name to show: the account's full name, or its login name. |
| `has-avatar` | `in` | `bool` | Whether the user has a picture. |
| `avatar` | `in` | `string` | The user's picture, a file's path for `Images.contain`; empty while `!has-avatar`. |
| `dirs` | `in` | [`UserDirs`](UserDirs.md) | The user's well-known folders, from `user-dirs.dirs` in `$XDG_CONFIG_HOME` (`~/.config`): the folder the user chose, else the English name under the home directory. Empty until a counting window reads it for the first time, and while `$HOME` isn't set. It follows the file while a counting window reads it.<br><br>Kept current only while a counting window reads it. |

## Use

```slint
import { User } from "@atria/user.slint";
```

Shown in `examples/features/user`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 1 more.
