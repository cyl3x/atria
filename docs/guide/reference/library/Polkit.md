# Polkit

A global of the `@atria` library, declared in `polkit.slint`.

The session's Polkit authentication agent: polkit asks to authorize an action, the user answers
PAM's questions here, and polkit's own helper checks the answers. The shell is the session's
agent only while a `Logic` window places `PolkitAgent {}`; without one another agent
(polkit-gnome) may serve the session. Requests are answered one at a time; show the dialog while
`Polkit.has-request`, which reads the request from `Polkit.request`.

`request` is meaningful while `has-request`. The helper that asks PAM starts once a window that
shows the global has presented a frame on an output, so `request.phase` is `starting` while the
dialog is out of sight, an output that is off included; a dialog needs nothing for it. A request
that no window shows within five seconds is cancelled. Show the request's `details` (the program
and command line of a `pkexec`) next to the `message`, since the user decides on them.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service runs and a helper can be reached. While it isn't, `has-request` stays false and the actions do nothing. Its `availability` is `not-running` without a polkit helper or polkitd, and `in-use` while another agent is registered for the session, such as polkit-gnome. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `has-request` | `in` | `bool` | Whether polkit asks something: show the dialog. |
| `request` | `in` | [`PolkitRequest`](PolkitRequest.md) | The request being answered; meaningful while `has-request`. |
| `queued` | `in` | `int` | How many more requests wait behind this one. |

## Queries

| Signature | Description |
|---|---|
| `pure callback answer-attempt(request-id: string) -> PolkitAttempt` | How the latest `answer` call on this request-id went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback answer(request-id: string, text: string)` | command | Answers `prompt` of the request `request-id` names. Its attempt (`answer-attempt(request-id)`) is `busy` while PAM checks, then `done` once PAM accepted, or `failed`: `wrong-secret` for a refusal, `ended` where the helper gave up, `not-found` for another request than the one being answered, `not-allowed` unless its `phase` is `prompt`, `invalid` for an answer with a line break or over 510 bytes. The text isn't kept, logged, or put in any state: clear the field that held it. |
| `callback select-identity(request-id: string, identity-id: string)` | command | Authenticates the request `request-id` names as another of the `identities`, starting over; does nothing for a user that isn't one, or for another request. |
| `callback cancel(request-id: string)` | command | Cancels the request `request-id` names, if it is the one being answered: polkit learns that the user refused. |

## Use

```slint
import { Polkit } from "@atria/polkit.slint";
```

Shown in `examples/features/polkit`, `examples/cytria`, `examples/gnotria`, `examples/noctria`.

How-to: [An authentication dialog](../../how-to/polkit.md).
