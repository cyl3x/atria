# 0033. What a config sees from outside is bounded and cleaned where it enters; sandboxed senders get fewer privileges

Status: accepted

## Context

Notifications, tray items, media players, access point names, window titles and the output of spawned commands come from programs and the air, and reach a config that lays them out and may render them. Any of them can be huge, contain control or bidirectional characters, or name a file the sender should not be able to make the shell show.

## Decision

- Text is bounded where it enters, on the services thread, before it is published, through the shared limits in `atria-core`: names, titles and labels 256 characters, bodies and tooltips 4096, 8 notification actions, 300 menu entries, 32 list items. Control characters (other than newline and tab) and the bidirectional controls are removed. The limits are named constants every service uses.
- D-Bus bodies and container values an app's mirror keeps are capped (`Mirror::cap_bodies`), and media players and their numbers are capped per connection and overall.
- A spawned command's output is bounded: a one-shot run accepts 1 MiB of stdout before the process is killed, a followed line is cut, and only the tail of stderr is kept.
- A sender in a Flatpak or Snap sandbox, or one that cannot be checked, gets fewer privileges: a notification's `app_icon` and `image-path`, and a player's `file://` art, are kept only as icon names or left empty, because the shell is not sandboxed and would show a file the sandbox cannot read to an app that may record the screen. `atria-dbus` has the one rule for it (`is_sandboxed`); icon lookup takes names, never paths.
- Pictures decode off the UI thread under size caps and read only regular files.
- Outside input is untrusted in code too: no `unwrap`, `expect` or indexing ([0002](0002-panic-unwind-and-recovery-classes.md)).

## Consequences

- A hostile or broken sender can fill its own entry up to the limit, never the shell.
- A legitimate long text is cut; the limits are generous for display.
- The sandbox check costs one `/proc` read per connection, off the services thread.

See [coding guidelines](../guidelines/coding.md).
