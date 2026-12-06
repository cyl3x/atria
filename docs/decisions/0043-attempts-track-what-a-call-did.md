# 0043. An attempt tracks how the latest call of an action on its target went

Status: accepted (amends [0015](0015-five-verbs-read-ask-call-place-handle.md); [0041](0041-a-call-or-an-action-counts-its-window.md) stays)

## Context

A call to a service returns at once. Whether it worked was a `warn!` in a log (`NetworkManager refused activating a connection`), a field latched in state that the service forgets after a moment (`NetworkDevice.failure`), or a `pending` field on one answer. A config that wants a spinner for a call and its failure for a person had nothing to read, and what a config held for it (a number, a flag) was lost with the row that held it.

## Decision

**A binding reads a query, a handler calls an action, and anything can watch its attempt.**

- **"Query" is the word** for a pure callback with arguments that the actor answers (`#[query]`), and the lint is `query-in-handler`; the Rust declaration is `.query::<Q>()`. An action starts an effect once, from a handler, because a binding may run again at any time.
- **An attempt** is how the latest call of an action on a target went: `<action>-attempt(target)`, a pure callback that answers `<Global>Attempt { status, failure }`. `status` is `AttemptStatus { idle, waiting, busy, done, failed }`; `failure` is the global's `<Global>Failure { reason, detail }` while `failed`. Every global's `<Global>FailureReason` starts with the shared `failed`, `unavailable`, `not-found`, `not-allowed`, `timed-out` and `invalid`, then its own. A query that can fail has the same, answered from its answer and failure.
- **The key** is the action's name and the values of the fields its derive names as the target (`target = <field>`, `(<fields>)` or `none`), never guessed. Every action declares what it does: a **setter** wants a value (a newer call for the same target replaces an older one) or a **command** does something once (`repeat` sends every call). A call made while the service is unavailable, the first start included, waits within the service's bound (`Service::WAIT`, 10 s) and then fails as `unavailable` (dropped with a log line where it has no attempt); a `no_wait` command, which must not run late (any that carries a secret, which the derive enforces; a power action; an answer to a prompt), is refused at once.
- **Where it lives:** one table per service, shared by the UI thread (which begins an attempt in the click handler, so `busy` shows in the next frame in every window) and the services thread (which ends it, and refuses what the queue drops). A call within a busy attempt joins it (the same wanted value, never sent twice) or replaces it (the older call's end is ignored). The wanted value is kept as a keyed hash, so a passphrase is never held.
- **Lifetime:** an attempt lives while it is watched. A busy one stays until it ends; an ended one stays while a counting window calls its `-attempt` and for 2 s when none does (at most 64), then reads `idle`. Nothing is scheduled at rest, and the UI is woken only for an attempt a window watches.
- **The service's side:** an action returns `Done<Reason>` (`Err(Failure::new(reason, detail))` refuses and keeps the run; `?` on the service's own error ends the run as before and fails the attempt `unavailable`), keeps the attempt for later with `ctx.attempt()` (an `Attempt<Reason>`, taken once per handler), or begins an attempt for a try it started itself with `ctx.begin_attempt(&action)` (NetworkManager activating on its own), recorded only while watched. The service's surface refuses at compile time what would leave an attempt unreported: an attempt in a global without `failure`, a handler of an action with an attempt that doesn't return `Done`, and a `Done` of another reason. A query fails with `ctx.fail(&query, failure)`; the last answer stays.
- **One attempt for several actions:** an action that is another's variant (a save of a region beside a save) says `reports = Other` (its target is `Other`'s, by field name): a call of it begins `Other`'s attempt on the UI thread at the call, with this action's own arguments as the wanted value, so `busy` shows in the next frame and a window sees the old end replaced; `begin_attempt` is for attempts nobody called.
- **Opt-in:** an action or a query gets an attempt (`attempt` in the derive) only where a UI shows its progress or failure. The others log a failure at `warn`. Adding an attempt later breaks nothing.

## Alternatives

- **Operation numbers:** an action returns a number that the config passes to `operation(n)`. The config holds the handle, and a handle held by a row is lost when the row is made again.
- **A last-failure slot per global:** one failure, shared by every call, which a later call overwrites.
- **State only:** a failure as a field of the object, which the service forgets, and which can't say which call failed.

## Consequences

- Amended December 2026: a query's list answer is kept in a model per call across answers. Its rows that stay are kept, a row that changed is set in place when the list has as many rows as before, and a picture is made once per pixel buffer while something shows it.
- Breaks: `Network.activate` and `deactivate` become `Network.set-active(id, active)`; `NetworkDevice.failure` and `NetworkTraffic.pending` go, for `set-active-attempt`, `connect-access-point-attempt` and `traffic-attempt`; `NetworkFailureReason` starts with the shared reasons (`unknown` is `failed`, `timeout` is `timed-out`); the lint `ask-in-handler` is `query-in-handler`; `#[service(asks(…))]` is `queries(…)`; every action declares `setter` or `command` (`coalesce` and `drop_while_unavailable` go), and a call that waited for an unavailable service without a bound now waits at most the service's bound.
- A call that joins an attempt that is just ending is accepted: it asked for the same state, and that state was reached.
- A list answer no longer has a `<query>-pending` companion, and `<query>-attempt` says whether a query is answered.
- The authentication services (lock, Polkit, pinentry, greetd) report their answers as attempts. An answer's value is a `Secret`, so the table holds only its hash, and every one is a `no_wait` command: a service that is away refuses it at once, so no answer runs late.
- An ended attempt that no window watched is read again by a binding that watches it later: a window hidden while the service works shows the end when it is shown, not the state its binding kept.
- The other services move to attempts one unit at a time; until then their `pending` and `failure` fields stay.
- An attempt may end long after the service is quiet (a connection that comes up later), which is why it is not [0041](0041-a-call-or-an-action-counts-its-window.md)'s hold.
