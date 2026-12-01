# Greetd

A global of the `@atria` library, declared in `greetd.slint`.

Logging in through greetd, for a greeter config: the users and sessions to choose from, and the
login as PAM asks its questions.

The shell quits once greetd accepted a session, so greetd can start it.

`user-id` and `prompt` are empty outside the phases that give them meaning, and `phase` says
which. A question PAM leaves blank is a `prompt` phase with an empty `prompt`.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the shell runs under greetd and reaches it. While it doesn't, the rest is empty: `phase` is `idle`, and so are the users and sessions. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `phase` | `in` | [`GreetdPhase`](GreetdPhase.md) | Where the login is. |
| `user-id` | `in` | `string` | The user a login is under way for, from `login` until it fails or is cancelled; empty otherwise. |
| `prompt` | `in` | `string` | PAM's question while `prompt`, such as `Password:`. |
| `prompt-secret` | `in` | `bool` | Whether the answer to `prompt` is hidden, as a password's is. |
| `notices` | `in` | \[[`GreetdNotice`](GreetdNotice.md)\] | What PAM said during the login, oldest first: what a security key or a second factor asks for, or why an account is locked. Kept when the login fails. |
| `users` | `in` | \[[`GreetdUser`](GreetdUser.md)\] | The users to choose from, by uid: accounts with a login shell and a uid from 1000 to 60000. |
| `sessions` | `in` | \[[`GreetdSession`](GreetdSession.md)\] | The Wayland sessions to choose from, by name. |
| `has-remembered-user-id` | `in` | `bool` | Whether a login that started a session is remembered, and its user is still in `users`. |
| `remembered-user-id` | `in` | `string` | The `id` of the user of the last remembered login, which a config preselects; empty while `!has-remembered-user-id`. Each user's own session is `last-session-id` in `users`. |

## Queries

| Signature | Description |
|---|---|
| `pure callback login-attempt() -> GreetdAttempt` | How the latest `login` call went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback login(user-id: string, password: string)` | command | Begins a login for `user-id`, ending the one under way. A `password` answers PAM's first hidden question, so it may be typed before PAM asks; with an empty one, PAM's questions show as `prompt`. Any name may log in, also one not in `users`.<br><br>Its attempt (`login-attempt`) is the whole conversation's: `busy` while greetd works, whether on the login, an `answer` or a `start`; `done` once greetd waits for the user (a question, or an accepted user) or accepted the session; `failed` with `wrong-secret` for a wrong password or a locked account, `failed` for another error of greetd (`detail` is greetd's description), `cancelled` once `cancel` ended the login (not a failure to show), `invalid` without a user and `not-allowed` once a session is starting. A new `login` replaces it. |
| `callback answer(text: string)` | command | Answers `prompt`. It does nothing without a question. What it leads to is `login-attempt`: a call begins the login's attempt again at once, and one that does nothing ends it as the login stands. |
| `callback start(session-id: string, remember: bool)` | command | Starts the session `session-id` once the user is authenticated: at once if they are, else as soon as PAM accepts them, so it may follow `login` right away. With `remember`, greetd's acceptance makes the user the `remembered-user-id` and the session their `last-session-id`; without, nothing is remembered, as for a login by a controller's PIN that the keyboard's next one shouldn't follow. It does nothing without a login under way or for a `session-id` that isn't in `sessions`. What it leads to is `login-attempt`, which stays `busy` until greetd has accepted the session; a call begins it again at once, and one that does nothing ends it as the login stands. |
| `callback cancel()` | command | Ends the login under way. |

## Use

```slint
import { Greetd } from "@atria/greetd.slint";
```

Shown in `examples/features/greetd`, `examples/greeter`.

How-to: [A greeter](../../how-to/greeter.md).
