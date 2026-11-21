# Lock

A global of the `@atria` library, declared in `lock.slint`.

Locking the session and unlocking it through the authentication methods the administrator set
up, for a config with a `LockWindow`. The compositor locks the session when `phase` becomes
`locking`, shows only the `LockWindow`s while it's `locked`, and unlocks once a method's
authentication succeeds: nothing else unlocks, and no action of this global does.

Every lock has one typed method, the password, and may have passive ones (a fingerprint reader,
a camera, a security key). The typed method starts when `answer` first sends text, so nothing
runs for it before that; its PAM stack asks `prompt` and may ask again (a code after the
password), and `answer` answers each question. Passive methods run while the session is locked,
whether or not a window shows them; `methods` is for showing their state. The first method that
authenticates unlocks the session and ends the others.

The methods are `[atria.lock.methods.<id>]` in `settings.toml`: `label`, `passive` and
`pam-service` (`atria-lock` for the typed method `password`, `atria-lock-<id>` for another by
default). Exactly one method is typed, and at most eight are set. A passive method's PAM stack
must not use `pam_faillock`: the conversations nobody is at would count toward locking the
password out, so such a method is unavailable. The NixOS module installs the PAM services.

A lock window clears its password field after 10 s without an edit and whenever `phase` leaves
`locked`, and disables it while `keyboard-elsewhere`: an answer that was typed and not sent
would otherwise sit in a field on a screen anyone can walk up to.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service runs and can authenticate: its helper `atria-lock-auth` is beside the shell's binary and the PAM service of the typed method is installed. While it doesn't, `lock` and `answer` do nothing, so the session is never locked without a way to unlock it, and `phase` stays what it was. Its `availability` is `not-configured` while the PAM service `atria-lock` is missing (a file `/etc/pam.d/atria-lock`; on NixOS, `programs.atria.enable = true` installs it); until then nothing locks. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `phase` | `in` | [`LockPhase`](LockPhase.md) | Where the lock is. |
| `locked` | `in` | `bool` | Whether the session is locked: `phase` is `locked` or `unlocking`. `LockWindow`s show while `phase` isn't `unlocked`. |
| `checking` | `in` | `bool` | Whether the typed method is checking what `answer` sent. PAM may take seconds (it delays after a refusal); answers sent meanwhile are dropped. |
| `awaiting` | `in` | `bool` | Whether the typed method waits at a later question than its first, such as a code after the password: `prompt` says which, and `answer` answers it. False before the first answer and while `checking`. |
| `failures` | `in` | `int` | How many answers were refused or couldn't be checked since the session locked. |
| `keyboard-elsewhere` | `in` | `bool` | Whether another client has the keyboard while the session is locked, which sway allows a layer surface that maps and an Xwayland window that asks for it. What is typed goes to that client, so a lock window disables its field and says so while this is true. The runtime takes the keyboard back by making the lock surface again, a few times per lock, and this turns false when a lock surface has it. |
| `retry-in` | `in` | `duration` | How long `answer` refuses text still: after five wrong answers in a lock the service waits 30 s, which doubles with each wrong one after, up to ten minutes, and a new lock starts over. Zero while answers are taken. It is the time left when the state was published and isn't counted down: the state is published again when the wait is over, so a lock window shows it as text and enables its field when it is zero. |
| `answerable` | `in` | `bool` | Whether text sent with `answer` would be taken now: `phase` is `locked`, nothing is `checking`, no wait after wrong answers is left, and no other client has the keyboard. A lock window enables its field while this is true. |
| `prompt` | `in` | `string` | The typed method's question, such as `Password:`; its own label before it asks anything. |
| `prompt-secret` | `in` | `bool` | Whether the answer to `prompt` is hidden, as a password's is. |
| `notices` | `in` | \[[`LockNotice`](LockNotice.md)\] | What the typed method's modules said during the attempt, oldest first, such as that an account is locked for ten minutes. Kept after a failure and cleared when the next attempt begins. |
| `methods` | `in` | \[[`LockMethod`](LockMethod.md)\] | The passive methods, by name, for showing how each stands.<br><br>Kept current only while a counting window reads it. |

## Queries

| Signature | Description |
|---|---|
| `pure callback lock-attempt() -> LockAttempt` | How the latest `lock` call went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |
| `pure callback answer-attempt() -> LockAttempt` | How the latest `answer` call went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback lock()` | command | Locks the session, once the service is available and the config has a `LockWindow`; the same as `loginctl lock-session` and a suspend do. Its attempt (`lock-attempt`) is `busy` until the compositor has locked, then `done`, or `failed` as `refused` where it won't lock, and as `not-allowed` while the session is being unlocked. It is `done` at once while locked. |
| `callback answer(text: string)` | command | Sends `text` to the typed method: it starts the method, which asks PAM, or answers the question it waits at (`awaiting`). Accepted by PAM, it unlocks the session. Its attempt (`answer-attempt`) is `busy` while PAM checks, then `done` once PAM accepted or asks a further question, or `failed`: `wrong-secret` for a refusal, `error` for a check that couldn't be made, `not-allowed` unless `answerable` is true or the method is `awaiting`. The text isn't kept, logged, or put in any state: clear the field that held it, here and after 10 s without an edit. |

## Use

```slint
import { Lock } from "@atria/lock.slint";
```

Shown in `examples/features/lock`, `examples/cytria`, `examples/gnotria`, `examples/lock-shell` and 2 more.

How-to: [A lock screen](../../how-to/lock-screen.md), [A power menu](../../how-to/power-menu.md).
