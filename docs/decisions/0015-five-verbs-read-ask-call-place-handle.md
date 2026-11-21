# 0015. A config talks to services through five verbs: read, ask, call, place, handle

Status: accepted (amended by [0043](0043-attempts-track-what-a-call-did.md))

## Context

A config must say what it needs from a service, and that is also how a service learns what work to do. Several mechanisms for the same thing (flags, per-element demand properties, query kinds with modifiers) are hard to learn and easy to get wrong.

## Decision

| Verb | What | Example |
|---|---|---|
| read | a property; reading observes it | `System.cpu` |
| ask | a pure function with arguments; asking observes with them | `Calculator.answer(text)`, `System.cpu-every(1s)` |
| call | an action, from a handler | `Audio.set-volume(id, value)` |
| place | an activity element; it acts while it exists in a counting window | `ClipboardHistory {}` |
| handle | an event, as a typed callback of a window | `callback audio-sink-changed(volume: float, muted: bool);` |

- Slint enforces "ask in bindings, call in handlers": an impure call in a binding is a compile error.
- A rate is an ask on the same property with the same type: `System.cpu` reads at its default, `System.cpu-every(1s)` returns the same `SystemCpu` at 1 s. It is generated for every rate-driven property, and windows join at the shortest interval.
- An ask whose answer is a list has a `<ask>-pending` companion, because pending and answered-empty look alike.
- An ask's handler reads the shared common property and returns it; the probe only detects use, so a struct is built once per update, not once per caller.
- Events are typed window callbacks, because a component cannot handle a global's callback. `atria check` verifies names and signatures, and each global's event prefix is reserved so an IPC handler cannot take it.
- What a window reads, asks or places is the demand ([0014](0014-lifetime-by-reference-work-by-use.md)); there is no separate way to state it.

## Consequences

- A config author learns five things.
- `atria check` explains missing demand: `activity-missing`, `query-in-handler`, `event-unknown`, `event-signature`. `atria msg why <Global>` shows what holds a service.
- A changed interval costs one extra immediate read.
- An ask in a handler answers once, with pending at first.

See [concepts](../guide/concepts.md) and [lints](../guide/lints.md).
