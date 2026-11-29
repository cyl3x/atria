# Pinentry

A global of the `@atria` library, declared in `pinentry.slint`.

GnuPG's pinentry: gpg-agent asks for a passphrase or PIN, or a confirmation, and the user
answers here instead of in a window of another program. The shell listens for the pinentry
program only while a `Logic` window places `PinentryAgent {}`; without one, gpg-agent's pinentry
program runs its fallback or refuses. Set gpg-agent's `pinentry-program` to `pinentry-atria`,
the small program that forwards its questions to the shell. Show the dialog while
`Pinentry.has-request`, which reads the question from `Pinentry.request`.

`request` is meaningful while `has-request`.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service runs. While it isn't, `has-request` stays false and the actions do nothing. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `has-request` | `in` | `bool` | Whether a request is being asked: show the dialog. |
| `request` | `in` | [`PinentryRequest`](PinentryRequest.md) | The question being asked; meaningful while `has-request`. |
| `queued` | `in` | `int` | How many more requests wait behind this one. |

## Queries

| Signature | Description |
|---|---|
| `pure callback answer-attempt(request-id: string) -> PinentryAttempt` | How the latest `answer` call on this request-id went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback answer(request-id: string, secret: string, repeated: string, store: bool)` | command | Answers a `pin` request with the passphrase, and `repeated` with what the second field holds (ignored without `has-repeat-prompt`; when they differ the request stays). The text isn't kept, logged, or put in any state: clear the fields that held it. Each action names the request it is for (`request-id`, the `id` of `request`) and does nothing for another: gpg asks again after a wrong passphrase, and a request can be replaced while the user types.<br><br>Its attempt (`answer-attempt(request-id)`) is `busy` once the answer went to gpg-agent, until gpg-agent has checked it: `done` when it took the passphrase, `failed` as `wrong-secret` when it asks again (`detail` is its words, which the new request carries as `error` too), as `mismatch` for two different fields, as `not-found` for another request than the one asked, as `invalid` for a request that wants no passphrase. The answered request stays as `request` while it is busy, until gpg-agent's next command, and takes no more actions. |
| `callback confirm(request-id: string, ok: bool)` | command | Answers a `confirm` or `message` request: `true` is OK, `false` the third button. |
| `callback check-quality(request-id: string, secret: string)` | command | Asks gpg how good the passphrase typed so far is; the answer arrives as `quality`. Does nothing without `has-quality-bar`. Call it when the field changes: the check goes out 300 ms after the last call, so a key per call sends one check. |
| `callback stop-timeout(request-id: string)` | command | Stops the request's timeout, as when the user has started to answer; `has-timeout-end` turns false. Does nothing for a request without a timeout or one that ended. |
| `callback cancel(request-id: string)` | command | Cancels the request: gpg learns that the user did. |

## Use

```slint
import { Pinentry } from "@atria/pinentry.slint";
```

Shown in `examples/features/pinentry`, `examples/cytria`.

How-to: [A passphrase dialog](../../how-to/pinentry.md).
