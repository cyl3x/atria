# 0011. Every D-Bus client shares one property mirror; test fakes are our own

Status: accepted

## Context

Most services are D-Bus clients (NetworkManager, BlueZ, UPower, MPRIS, the tray, notifications). Each parsed the same property traffic itself and asked the bus again after every signal.

## Decision

- `atria-dbus` holds the shared kit: the bus connection, owners that follow a well-known name (a service's wait for its backend), the property mirror, a launcher for scopes, and the lenient reader of `a{sv}`.
- The mirror caches objects' properties. It fills an object with `GetAll`, applies `PropertiesChanged` values as they arrive, re-reads only the invalidated properties, and follows an object manager's `InterfacesAdded` and `InterfacesRemoved`. Each object keeps the serial of the last message applied, so a reply that crosses a signal on the wire never overwrites a newer value. A filter limits an interface to the properties a service shows, so device chatter wakes nobody.
- The mirror and the owners are poll-shaped sources for the actor runtime ([0010](0010-work-for-reconciliation.md)).
- A service never puts a zbus type in its public interface. The Slint shapes derive from the Rust types ([0009](0009-typed-service-surface.md)).
- Tests run against fakes of our own, in `atria-headless-fakes`, on private buses; no test reaches the user's session.

## Consequences

- A property shape is parsed once, and a signal about an untracked object costs nothing.
- A fake is a few hundred lines of Rust we control and can make misbehave, where a generic D-Bus mock would hide the cases that matter.
- Core stays free of zbus.

## Alternatives considered

- A mirror per service: the same parse and read-after-signal in each.
- python-dbusmock for the fakes: another toolchain, with no control over the protocol's edge cases.
