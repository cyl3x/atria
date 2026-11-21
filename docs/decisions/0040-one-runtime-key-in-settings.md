# 0040. The runtime owns one key of settings.toml, `atria`

Status: accepted

## Context

`settings.toml` belongs to the config: its top-level keys fill the `Settings` global and its tables fill the config's globals ([0021](0021-settings-toml-fills-globals.md)). The runtime reads a few settings of its own, such as the lock's methods. A key reserved per setting would take another name from every config each time the runtime reads one more.

## Decision

- The runtime owns exactly one top-level key, `atria`. Everything it reads from `settings.toml` lives under it: `[atria.lock.methods.<id>]` for the lock ([0030](0030-authentication-methods.md)).
- A config never sees `atria`: it fills no property or global, and a `Settings` property named `atria` is a compile error that names the reserved key.
- The runtime's own tables are read once per process, through `Settings::runtime`.
- A top-level `[lock.methods]` configures nothing and is reported as moved to `[atria.lock.methods]`.

## Consequences

- A later runtime setting takes no name from any config.
- A config that used a table or property called `atria` must rename it.

## Alternatives considered

- A key per setting (`lock`, then more): each one is a name no config may use again.
- A second file for the runtime's settings: a Nix module would write two files for one config.

See [the config model](../architecture.md).
