# 0012. A lease is a temporary override that restores only what it changed and survives a restart

Status: accepted

## Context

A config sometimes needs to change a setting for a while: a power profile during a presentation, or do-not-disturb during a call. Putting the previous value back blindly overwrites a change someone else made meanwhile.

## Decision

- `atria-lease` holds the rules, pure and tested, and a file store under `$XDG_STATE_HOME/atria/leases/`. Each service applies them to its own setting.
- A lease records the value it wrote (`applied`), the value it found (`restore`) and when it ends.
  1. It ends by writing `restore` back only while the setting still holds `applied`; otherwise it goes away and leaves the setting alone.
  2. A lease over a lease keeps the first one's `restore` while the setting still holds what the first applied, so replacing a lease never makes its value the one to go back to. If the first lost the setting to someone else, the new one restores what it finds now.
  3. The end is an absolute time (`SystemTime`), so it means the same after a restart. A lease with no duration lasts until released.
  4. Time is an argument: nothing in the rules reads a clock, so expiry, a foreign change and a restart are unit tests.
- What counts as a change by someone else is the service's, per setting: the power profile read back differs from `applied`; do-not-disturb is changed by another client.

## Consequences

- A user's own change always wins, and a restart resumes or ends a lease correctly.
- A lease is data in a file; a service with a lease holds a timer for its end only while one exists.
- A setting that has no way to tell a foreign change cannot have a lease.

See [services](../development/services.md).
