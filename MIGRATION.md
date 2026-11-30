# Migration

The breaking changes of each release, newest first, and the edit each needs; everything else is in the release notes. Until 1.0 a change to the public interface lands without a transition period ([ADR 0006](docs/decisions/0006-public-interface-promise.md)); `atria check` points at every line that no longer compiles.

## Unreleased

### `Sources.user-dirs` became `User.dirs`

`Sources.user-dirs` and the `SourceUserDirs` struct are gone. The folders are `User.dirs` (the struct is `UserDirs`), beside who the user is: `User.id` (the login), `User.name` (the full name, else the login), `User.has-avatar` and `User.avatar` (the picture in AccountsService's icons directory, else `~/.face`). The machine's name is `System.host-name`. A config no longer needs `id`, `getent` or `/proc/sys/kernel/hostname` through `Sources.output` for these, and the `~/.face` path goes. `User` has no `available`: nothing can be absent.

```slint
// fragment: before
import { Sources } from "@atria/sources.slint";
property <string> pictures: Sources.user-dirs.pictures;
```

```slint
// fragment: after
import { User } from "@atria/user.slint";
property <string> pictures: User.dirs.pictures;
property <string> who: User.name + "@" + System.host-name;
```

### `pointer-regions` became `InputRegion`

`LayerWindow.pointer-regions` and the `PointerRegion` struct are gone. Put an `InputRegion` into each element that takes the pointer; `pointer-input: PointerInput.regions` keeps its meaning, the window takes the pointer only there.

```slint
// fragment: before
pointer-input: PointerInput.regions;
pointer-regions: [{ x: panel.x, y: panel.y, width: panel.width, height: panel.height }];
panel := Rectangle { /* … */ }
```

```slint
// fragment: after
pointer-input: PointerInput.regions;
panel := Rectangle {
    InputRegion { width: parent.width; height: parent.height; }
    /* … */
}
```

The region follows the element wherever it is, so offsets you computed by hand for a nested or moving element go.
