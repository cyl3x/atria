# 0045. A service declares its surface on the `Service` trait, and the trait's bounds refuse a wrong handler

Status: accepted (amends [0008](0008-actor-service-model.md), which chose `#[service]` over a builder)

## Context

[0008](0008-actor-service-model.md) rejected a builder without the macro because a handler with a wrong signature compiled and was silently ignored. The builder's registration methods have since been given bounds on the handler type (`Handler`, `Hook`, `Reported`, `Allowed`), each with a message that names the method.

## Decision

**A service is `impl Service`: its `surface` declares the globals and registers the handlers, `start` and `work` run it. `#[service]` is gone.**

- A handler of the wrong shape (a reference for the action, `&Ctx`, a `&self` receiver, a wrong return, a missing `Done`, a `Done` of another reason) fails to compile at the `.action(…)` call that registers it.
- A surface that gives one action two handlers fails its check ([`check_generated`](../development/services.md#the-generated-file) and registration).
- The derives (`View`, `Action`, `Query`, `Activity`, `Event`, `Shape`, `FailureReason`) stay.

## Consequences

- One declaration site per global instead of an attribute and marked methods; the handlers are plain methods in an `impl` block.
- Core's compile-fail cases test the trait path's messages.
- Breaks: a Rust service written with `#[service]` is rewritten as `impl Service`. The Rust crates are unstable ([0006](0006-public-interface-promise.md)).

## Alternatives considered

- Keeping both forms: two ways to say one thing, and the macro's expansion to maintain.

See [services](../development/services.md).
