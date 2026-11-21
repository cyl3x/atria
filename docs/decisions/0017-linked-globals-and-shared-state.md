# 0017. A service global and the `State` and `Saved` globals are one value linked into every window

Status: accepted

## Context

Slint keeps a copy of every global in each window. Converting and setting each update into every copy costs time that grows with the number of windows, and each window created later has to catch up.

## Decision

- Every `in` and `in-out` property a service fills has one common property. Each window's copy is linked to it with `Property::link_two_way` when the window is created. An update converts and sets a value once, whatever the number of windows. Lists keep one `VecModel` per list path, shared by every window.
- The first window of a global fills the common properties from the service's latest state; a window created later, or in the second compile ([0022](0022-compile-pipeline.md)), only links and reads the current value.
- The same holds for the config's `State` global (kept across reloads) and `Saved` global (also across restarts, in `$XDG_STATE_HOME/atria/saved.json`, written one second after the last change). A property is matched by name and keeps its value while its type still fits. Script service globals ([0018](0018-building-blocks-not-style.md)) are linked like any service's.
- The runtime follows what the config owns with Slint's change trackers, not polling: the placement of a window while it shows, `shown-while`, and `Saved`'s write.

## Consequences

- A write is visible in every window at once.
- The link comes before a window's `init`, so an `init` that assigns a shared property overwrites it for every window and on every reload.
- The runtime depends on Slint's internal change-tracker API, pinned to the exact version.
- Globals no service fills (`Settings`, `Surface`, `Screen`, `Placement`, the config's own) are not linked.

## Alternatives considered

- Replaying every update into each window's copy: cost proportional to windows, plus catch-up logic for hidden ones.
- A `changed` callback in every config that calls into the runtime: boilerplate the compiler cannot check.
