# 0029. Only PAM unlocks the session; a lock is made only when it can be unlocked

Status: accepted

## Context

A lock screen is the shell's most security-sensitive part. A config draws it, so the config must not be able to unlock, and a crash, a reload or a missing PAM service must never leave a session locked with no way to open it, or open without a password.

## Decision

- The compositor's `ext-session-lock-v1` lock is driven by a state machine in the lock service: `unlocked`, `locking`, `locked`, `unlocking`, `unlocked`. The UI-side surface locks the compositor at `locking` and unlocks it at `unlocking`, and at no other phase.
- Only the success of an authentication method reaches `unlocking`, and only from `locked`. The `Lock` global has no unlock callback and no internal action unlocks. A verdict is read from the helper process the service started and waits for; a crash, a kill or an unknown code is a failure, never an acceptance, and a success while its conversation is not the active one is void.
- A lock is made only when it can be unlocked: while the helper `atria-lock-auth` or the typed method's PAM service is missing, the service is unavailable (`not configured`) and locks nothing. A config without a `LockWindow` cannot lock.
- PAM runs in the helper, never in the shell: the crate that talks to libpam is a dependency of the helper's `main` alone, so the shell never loads libpam or PAM's modules. The helper is not dumpable ([0032](0032-secrets-wiped.md)). Methods and their processes are [0030](0030-authentication-methods.md).
- The lock survives crashes. A marker file in the shell's private runtime directory exists from the moment a lock begins until the compositor has unlocked; a restarted shell that finds it locks again, so the user can unlock with the password. A lock refused for lack of a window or a valid config keeps the marker, and the next load locks again.
- `msg quit` is refused while the session is locked, because a clean exit is not restarted. A shell that stops while locked exits with a failure so that its unit restarts it. While locked, a watchdog is armed at runtime (`WATCHDOG_USEC` over `NOTIFY_SOCKET`) and pinged from the UI thread only while the services runtime's beat moved, so a hung UI or services thread is killed and restarted into a lock; it is disarmed when the compositor reports unlocked.
- Apps learn about the lock. The service sets logind's `LockedHint` on the session (a task with a time limit, so locking never waits for logind), and the inhibit service follows the hint, answers `org.freedesktop.ScreenSaver.GetActive` from it and sends `ActiveChanged`. The services stay independent; logind is the channel.

## Consequences

- A compositor that keeps a lock whose client died shows a solid colour until a new shell locks again; the way out without a shell is ending the session from a text console.
- A reload while locked recreates the lock windows from the new config; a config that does not compile keeps the current windows.
- A second factor is a method's PAM stack, not a feature of the service.

## Alternatives considered

- An unlock callback guarded by a check in the config: the config would hold the key.
- PAM in the shell: libpam and its modules would load into the shell, and PAM modules are not thread-safe.

See [architecture](../architecture.md) and [testing](../testing.md).
