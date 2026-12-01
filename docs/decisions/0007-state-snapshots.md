# 0007. Service state is published as snapshots re-read from the source, never derived from deltas

Status: accepted

## Context

A state kept by applying increments drifts: a missed or reordered event leaves it wrong until restart, and lag turns into broken behaviour.

## Decision

- A service publishes its whole state as a snapshot (`Service::State`, compared for equality before it goes out).
- A snapshot is read from the source: a property read, a list, a file.
- A D-Bus `PropertiesChanged` carries absolute values, so applying them is a read, not a delta. The mirror applies them as they come and re-reads only the properties a signal lists as invalidated ([0011](0011-shared-dbus-mirror.md)).

## Consequences

- A restart or a missed signal heals at the next read; there is no replay.
- A publish converts only the fields that changed, so a snapshot costs what its difference costs.
- Event-shaped facts are events (`handle`, [0015](0015-five-verbs-read-ask-call-place-handle.md)), not state a config has to diff.

## Alternatives considered

- Delta broadcasts to every subscriber: cheaper per message, with no recovery from lag.
