# Writing a service

A service is an actor that backs one or more globals of the `@atria` library. This page is the author's guide for a new service, in the repository or in a crate of your own. The model is in [architecture](../architecture.md) ([ADR 0008](../decisions/0008-actor-service-model.md), [ADR 0010](../decisions/0010-work-for-reconciliation.md)); the code to read beside it is [`crates/services/clock`](../../crates/services/clock) (functions and a rate, no backend) and [`examples/custom-service`](../../examples/custom-service) (an action and no work, registered from a binary of your own). [`crates/base/core/src/actor`](../../crates/base/core/src/actor) and [`crates/base/macros/src/lib.rs`](../../crates/base/macros/src/lib.rs) hold the API and the attribute grammar.

## The parts of a service crate

| File | What it holds |
|---|---|
| `src/view.rs` | the state's projection to the global (`View`), the queries, functions, actions, activities and events (the derives) |
| `src/service.rs` | the actor: its fields, and the `#[service]` block with `start`, `work_for` and the action handlers |
| `src/error.rs` | the crate's one error enum and its `Recover` implementation |
| `ui/<name>.slint` | the generated Slint file; never edited by hand |
| domain modules | parsers, stores, state mapping: plain code, tested without a system |

A service crate depends on `atria-core` (which re-exports the derives) and, where it talks to a bus, `atria-dbus`. It never depends on Slint, the runtime, the platform or another service, except the crate of a shared global (`atria-compositor`, [ADR 0024](../decisions/0024-compositor-backend-per-compositor.md)) and `atria-lock-pam` on `atria-lock`. Its dev-dependencies are `atria-test-support` and, for a daemon, a fake of it (`atria-headless-fakes`).

Every type that crosses to a config derives something from `atria_core::definition`, needs a `///` doc comment on itself and on each field, and the docs go into the generated file. Docs follow [the doc-comment rule](library-conventions.md#naming-and-shape). The generator appends the rate, watched, pending, over-state and activity paragraphs and the events' declarations, and defines "counting window" in the file's header; do not repeat them.

## Built-in services to read

| Topic | Read |
|---|---|
| state, view, a rate | `clock` |
| a function; a function over the state | `strings`; `applications` (search), `tray` (menu) |
| a query, with an attempt | `calculator` |
| pictures: a query's pixels; a view's rows | `icons`; `notifications`, `media` |
| a setter | `audio`, `backlight` |
| an action with an attempt, a kept try, an own try | `network`, `bluetooth`, `lock` |
| `reports = Other` | `protocols` (`save-region`), `greetd` (`answer`) |
| an activity | `network` (`NetworkSecretAgent`), `bluetooth` |
| events: plain, `reply`, `input` | `power`, `tray`, `pad` |
| several globals over one actor | `protocols` |
| a global shared by several services | `compositor`, with `sway` and `hyprland` |
| work: `every`, `held_with`, `process`, `at_wall` | `clock`, `network`, `calculator`, `power` |
| `wait_for_backend` | `network`, `audio` |

## State and view

The **state** is plain data the actor publishes: `Clone + PartialEq + Default + Send + Sync`. The **view** is what the global shows, derived from it on the UI thread by `Project` (a sketch; the clock's own view also has a context):

```rust
#[derive(Debug, PartialEq, View)]
#[view(global = "Clock")]
pub struct ClockView {
    /// Seconds since the Unix epoch, as of the last tick.
    #[view(rate = "60s")]
    pub now: f64,
}

impl Project<ClockState> for ClockView {
    fn project(state: &ClockState, (): &()) -> Self {
        Self { now: seconds(state.now) } // an i64 to f64 conversion
    }
}
```

`project` is a plain function of the state and the view's context: it may join, convert and filter, and it is tested without a window. The view's `Default` is what a config sees before the first state and while the service is unavailable; write it by hand where the empty value would be wrong (the clock shows the current time).

A global that shares its service with others, or whose backend may lack what it needs (a protocol the compositor doesn't have), narrows its own availability: `Project::unavailable(state)` returns the `Reason` (`NotSupported`, or `Starting` while the backend hasn't said) while the global can't work. The runtime then shows `available` false and that reason as `availability`, with the view's `Default`, so `if Global.available:` is the one guard for a config.

**View attributes** (`#[view(…)]` on the struct):

| Key | Meaning |
|---|---|
| `global = "Name"` | the global's name (required) |
| `availability`, `availability = "Backend"`, `available_doc = "…"` | adds `available` and `availability` first, for a global whose backend can be absent; `"Backend"` writes the standard doc ("Whether the service reaches Backend; the rest is empty while it doesn't."), and `available_doc` words another |
| `needed`, `needed_with = "Kind"` | the runtime runs the service whatever the config references: always, or while the config has a window of that kind (the lock) |
| `context = C` | what the projection and the functions share on the UI thread (`C: Context + Default`), such as an image cache; `()` by default |

**Field attributes:**

| Key | Meaning |
|---|---|
| `rate = "2s"` | read every 2 s while a counting window reads it, and a rate query `<field>-every(interval)` for any other interval |
| `watched` | read only while a counting window reads it |
| `activity = Type` | filled only while a counting window places that `Activity`'s element |
| `key = field` or `by_position` | on a `Vec` of structs: rows matched by that field, or by position |
| `long` | a list that can grow long |
| `has_doc`, `rename` | the doc of an `Option`'s `has-<field>`, and the Slint name |

An `Option<T>` field gets `has-<field>` before it. A rate-driven or watched field has an associated constant, the field name in upper case (`ClockView::NOW`), for `demand.reads` and `demand.rate`. Write costly fields `rate` or `watched`; a field with neither is always filled.

**Shapes.** `#[derive(Shape)]` makes a struct, a unit enum or a newtype (`#[shape(transparent)]`) cross to the config, named in Slint like the Rust type (`#[shape(name = "…")]` names it otherwise). A field takes `rename`, `note` (a `//` line above it in the generated file) and, on an `Option`, `has_doc`; a variant takes `rename`.

## Functions and queries

Both are pure callbacks with arguments, declared with `#[derive(Query)]`. They differ in who answers.

- **A function** is answered on the UI thread from its arguments, in the call: never pending, and the actor is not asked. Implement `Function<C>` by hand (`fn answer(&self, context: &C) -> Self::Answer`) and list the type in `functions(…)`. `Clock.format` is one. A function must not block.
- **A function over the state** implements `FunctionOver<State, C>` (`fn answer_over(&self, state: &State, context: &C)`): it answers in the frame that asks, from the state the windows show, and the binding runs again at every new state. Use it for searches, menus and sensors; never move such a query to the actor, which costs a pending frame per keystroke. `const READS: &[PropertyId]` names the view fields it reads (`&[View::FIELD]`): a counting window that calls the function reads them, so the service keeps them followed while the call stands. A function that can fail or wait has an attempt ([attempts](#attempts)) and implements `attempt_over`, which returns a `Progress<Reason>` (`Busy`, `Done` or `Failed(Failure<Reason>)`) and names the reason in the impl, `FunctionOver<State, C, Reason>`: its `<function>-attempt` is answered in the same frame from the same state, and a call reads what `READS` names.
- **A query** is answered by the actor: `#[query(answer = T)]` with `T: Shape + Default`, listed in `queries(…)`. Each argument set is asked once while a binding calls it. The actor answers with `ctx.answer(&query, answer)`; the answer's `Default` is what a binding sees while pending. Write `Default` by hand when the pending value must be a specific one. A query has an attempt only where a person acts on its failure (`Calculator.result`); a slow first answer is a `known` field of the answer (`NetworkTraffic.known`), and any other failure is logged at `warn`.

```rust
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = String)]
pub struct Format {
    /// Seconds since the Unix epoch, such as `Clock.now`.
    pub time: f64,
    /// The strftime pattern.
    pub pattern: String,
}

impl Function<ClockContext> for Format {
    fn answer(&self, context: &ClockContext) -> String { /* … */ }
}
```

- **`#[query(window_scale)]`** on an `f32` field makes it no argument: the runtime fills it with the scale of the window whose binding calls, and it is part of the ask's key, so the same call in windows of two scales is two queries (`Icons.icon` answers pixels = size × scale).
- **Answers are stored per query** and dropped when the query leaves. Answer only queries that are in the current demand (`ctx.demand().queries::<Q>()`); one that is not is dropped.

## Images

- **A query that answers a picture** returns `ImageAnswer` (`#[query(answer = ImageAnswer)]`), built from `Pixels` (decoded RGBA, shared by `Arc`). It needs no cache: the runtime converts an answer once and keeps the picture for as long as the answer stays.
- **A view with pictures in its rows** carries `Pixels` in the state and makes each `Image` on the UI thread. Give the view `#[view(context = C)]` with a `C: Context + Default` that holds an `ImageCache<Key>` and hands it out in `fn caches(&self, each: &mut dyn FnMut(&dyn Cached))`; `project(state, context)` calls `context.cache.picture(key, pixels)`. The cache makes a picture once for as long as the same pixels come, and prunes what a pass of the view did not ask for. `msg stats` lists each cache. Decode on the blocking pool, never on the UI thread.
- Pictures from files nobody vetted go through `atria-pictures`.

## Actions

One `#[derive(Action)]` struct per callback. The callback is named after the type in kebab case (`ConnectAccessPoint` is `connect-access-point`) and its arguments are the fields, in kebab case.

Every action says what it does, or it doesn't compile:

| Attribute | Meaning |
|---|---|
| `setter` | it wants a value: a newer call for the same target replaces one that waits, and a call while the service is unavailable, its first start included, waits within `Actor::WAIT` (10 s; `#[service(wait = "5s")]`) |
| `command` | it does something once; sent while the service is unavailable it waits as a setter does |
| `repeat` (with `command`) | every call is sent, though one is in flight: next track, seek |
| `target = field`, `target = (a, b)`, `target = none` | what the action acts on: the key of its attempt and, for a setter, what a newer call replaces by. A setter needs one, and a value besides it |
| `attempt` (with a target) | the global gets `<action>-attempt(target)` ([attempts](#attempts)); a target is a string, a number without a fraction, a flag or an enum, never a secret |
| `reports = Other` (with `command`) | the action has no attempt of its own: a call of it begins `Other`'s attempt, of the same global, and its target is `Other`'s, taken from the fields of the same names ([attempts](#attempts)). For `save-region` beside `save`, `answer` beside `login` |
| `no_wait` (with `command`) | now or never: while the service is away it is refused at once (with an attempt, `failed` as `unavailable`), never queued. For a call that must not run late: one that carries a secret (required), a power action, an answer to a prompt |
| `activates` with `#[action(token)] token: Option<String>` | the window collects an xdg-activation token first, for an action that starts or raises an application |

A secret argument is a `Secret` field (redacted `Debug`, wiped). The handler is `#[action] fn x(&mut self, a: A, ctx: &mut Ctx<Self>)`, and `ctx` may be left out. An action takes the callback of the first global, of another with `#[action(global = OtherView)]`, or of none with `#[action(internal)]`: one only the runtime, IPC (`atria msg action`) or another service sends.

### Attempts

An action or a query has an `attempt` only if the UI needs to show the feedback: a person waits on the result or acts on its failure ([ADR 0043](../decisions/0043-attempts-track-what-a-call-did.md)). Otherwise a failure is a misbehaviour recorded in the log at `warn`, and the state the view shows is the answer. A feature that adds an attempt ships a test config that shows its progress and failure.

- **Query and function.** `#[query(answer = T, attempt)]`. A query fails with `ctx.fail(&query, Failure::new(reason, detail))`: its `<query>-attempt` is `busy` until it is answered, then `done` or `failed`, and the last answer stays. A function implements `attempt_over`: `busy` while the state doesn't hold what it needs, then `done` or `failed`.
- **Reason type.** `#[service(failure = Reason)]` names it; the enum of the service's own variants takes `#[failure_reason]`, which puts the shared `failed`, `unavailable`, `not-found`, `not-allowed`, `timed-out` and `invalid` first, with a standard doc each, and derives what a reason needs (`#[failure_reason(not_allowed = "…")]` words one for the service). The attempt's types are named like every export, after the global's singular: `CalculatorAttempt` for `Calculator`, `CalculatorFailureReason` the reason.
- **Action.** A handler of an action with an attempt returns `Done<Reason>` (or `Done<Reason, Error>` where it uses `?` on the service's own error): `Ok(())` when it worked or when it kept the try (`let attempt = ctx.attempt();` then `attempt.done()`, `attempt.fail(…)` or `attempt.end(result)` once the daemon says), `Err(Failure::new(reason, detail))` to refuse and keep the run (`Done<Reason, Error>` converts it with `.into()`). An `Attempt` dropped unresolved fails, so a forgotten one shows.
- **`reports = Other`.** A call of the action begins `Other`'s attempt on the UI thread at the call, as a call of `Other` does (the key is `Other`'s name and the values of this action's fields named as `Other`'s target; the wanted value is this action's own arguments), and its handler reports through `Done` like `Other`'s. The action has those fields, `Other` is an action of the same global with an attempt, and the target fields have the same types: `check_generated` refuses the rest, and the derive refuses a missing field.
- **What `#[service]` refuses.** At compile time: a global with an action, query or function that has an attempt but no `failure = <Global>FailureReason`; a handler of an action with an attempt that doesn't return `Done` (it would end `done` the moment it returned); a `Done<R>` whose `R` isn't the global's `failure`; an internal action with an attempt.
- **A kept try.** `ctx.attempt()` returns an `Attempt<R>`, which a field or a call's result handler (it is `FnOnce`, so a closure moves it in) keeps and names the reason (`Option<Attempt<Reason>>`). A handler takes it once: a second `ctx.attempt()` in the same handler is inert, so a debug build panics at it. One dropped unresolved fails after the state of the turn it was dropped in, as an end does.
- **A try of the service's own.** One the service began itself (NetworkManager activating on its own, logind asking for a lock) is `ctx.begin_attempt::<View, _, _>(&Action { … })`, which takes the key and what it wants from the action as a window's call does, recorded only while a window watches it; a call a window makes that belongs to another action's attempt says `reports = Other` instead.

## Activities

Something a window places with parameters (which levels to warn at, whether discovery runs) is an **activity**: `#[derive(Activity)]`, a struct that is `Default`, whose fields each carry `#[join(min)]`, `#[join(max)]`, `#[join(union)]` (a `Vec`) or `#[join(any)]` (a `bool`). The generated element joins the parameters of every placed instance. List the type in `activities(…)`. In the actor, `demand.placed::<A>()` gives the joined parameters, or `None` while no counting window places one.

`#[activity(logic)]` marks a server or an agent (it answers a daemon's questions, owns a bus name, registers with a daemon); it is placed only in `Logic` windows, and the lint `activity-outside-logic` catches a misplacement. Anything that must keep working while every bar is hidden is `logic`.

**Element names** start with the global's singular, like every export, and name what they keep going:

- `Logic`-only roles end in a fixed noun: `…Agent` answers a daemon's questions (`NetworkSecretAgent`, `BluetoothPairingAgent`, the polkit and pinentry agents); `…Watcher` or `…Server` owns a bus name by the protocol's own term (`TrayWatcher`, `NotificationServer`);
- `Logic`-only by nature (`PowerBatteryAlert`, `PadPointer`): no role noun;
- window-scoped elements name the thing that runs while placed (`BluetoothDiscovery`, `NotificationHold`);
- no generic marker (`…Activity`, `…Element`).

## Events

`#[derive(Event)]` on a struct named after the event without the global (`BatteryLow` is `power-battery-low`), listed in `events(…)`. The fields are the handler's arguments and may be any `Shape`. Emit with `ctx.emit(event)` after publishing the state that caused it: a window's handler sees that state. `#[event(reply)]` delivers it to the window that last called an action of the global (a menu answers the window that opened it); `#[event(input)]` marks someone's input at a device, which only lock windows hear while locked. A held start that finds the state already past a threshold emits from `ctx.published()`. The generated doc gives the window's declaration (`callback power-battery-low(level: float);`).

A source that feeds an event follows the backend always: a hidden window that only declares the handler is no counting window.

## Needs and subscriptions

Needs decide what runs, never what you send. Publish when state changes, answer a query when you have the answer, handle every action; the runtime delivers only what windows read.

1. `start` runs with no needs.
2. A shown window that reads a field makes its need `Shown` (`Every(rate)` for a rate-driven field).
3. `subscriptions` is asked again, sees the need, and starts the item.
4. Hiding the window ends the need, and the next call leaves the item out: it stops.
5. A query's live arguments show in `needs.asked::<Q>()`.

```rust
fn subscriptions(&self, needs: &Needs<Self>) -> Subscriptions<Self> {
    let mut subscriptions = Subscriptions::new();
    subscriptions
        .watch("uevents", |b, cx| b.monitor.poll_changed(cx), Self::changed)
        .watch_if(
            needs.keyboards().is_wanted() || needs.keyboard().is_wanted(),
            "keyboard-hw",
            |b, cx| hw::poll_changed(&mut b.hw, cx),
            Self::changed,
        );
    subscriptions
}
```

`needs.keyboards()` is generated from the view's fields (`Need::No`, `Shown`, `Every(Duration)`); `needs.placed::<A>()` stays. A test builds needs with `Needs::<S>::default().showing(View::FIELD)`, `.showing_every(…)`, `.placing(…)` and `.asking(…)`.

`fn retry_when(config, cause) -> RetryWhen` says when a run that ended as unavailable starts again: `RetryWhen::socket(path)`, `sockets`, `directory`, `usable(dirs, check)`, `after(duration)`, `never()`, `from_future(…)`, and in `atria_dbus` `any_bus_name(bus, names)` and `every_bus_name`. The default is `RetryWhen::backoff()`.

A service not yet moved over keeps `work_for`, `Work`, `source`, `stream`, `held`, `held_with` and `wait_for_backend`; those names go at the rollout.

## The actor

```rust
#[derive(Debug)]
pub struct Network { /* what one run holds */ }

#[service(state = NetworkState, view = NetworkView, queries(Traffic),
          activities(NetworkSecretAgent), lane = Lane)]
impl Network {
    async fn start(config: &NetworkConfig, ctx: &mut Ctx<Self>) -> Result<Self, Error> { … }
    fn work_for(&self, demand: &DemandOf<Self>) -> Work<Self> { … }
    async fn wait_for_backend(config: &NetworkConfig, cause: &Error) -> Result<(), Error> { … }
    #[action] fn rescan(&mut self, _: Rescan) { … }
    #[action] fn connect_access_point(&mut self, a: ConnectAccessPoint, ctx: &mut Ctx<Self>) { … }
}
```

**Attributes of `#[service]`:** `state` and `view` (required); `functions(…)`, `queries(…)`, `activities(…)`, `events(…)`; `failure = Reason` (the reason type of the attempts, required by a global that has one); `wait = "5s"` (how long a call waits while the service is unavailable, 10 s by default); `lane = L` (what `ctx.spawn_in` orders calls by, `()` by default); `name = "…"` (the kebab case of the type by default; it is the service's name in `msg stats`); `queue = n` (how many actions may wait, 16 by default; a full queue drops the newest, logged). For several globals over one actor, declare each as `global(view = V, failure = Reason, functions(…), queries(…), activities(…), events(…))`; the first is the default.

**One service per global name.** Two registered services that declare the same global are refused, so a global that several services provide (`Compositor`) has its view, actions and state shape in a shared crate, and each service's crate implements `Project<ItsState>` for it. The runtime picks one backend at build time from the environment. A global that must stay available beside it (`Sway`) lives on the service that is registered whenever the first is the default.

**`start`** names the config and error types in the signature (`config: &Backends`, `Result<Self, Error>`). It is an `async fn`, or a plain `fn` when it awaits nothing (the clock). It connects and publishes the first state into `ctx`; the runtime marks the service available once `start` and the first reconcile are done, and a stop cuts it short. The **config** is what outlives runs: backends, or a counter that must not repeat; `()` for none.

**`work_for`** is a pure function of `&self` and the demand: quick, no side effects, and **no read of the clock**. A deadline comes from a field, never from `Instant::now()`: a read of the clock would move the timer at every call. It is called after every handler and demand change and again until the work settles.

**Handlers** are plain `fn` or `async fn` and return `()` or `Result<(), Error>`. The handler of a call's result (`spawn`, `spawn_in`) or of a source, stream or held item always takes `ctx`; only an `#[action]` may leave it out. Make a handler an `async fn` only when it awaits (clippy's `unused_async` otherwise). Every other method stays where it is: put the handlers of sources, timers and call results in a plain `impl` block below the service block.

**`wait_for_backend(config, cause)`** resolves once the backend whose absence ended a run with `Recovery::Unavailable` is back: its bus name has an owner, its socket exists. `cause` is the error that ended the run, so a service with several backends waits for the one that was missing. It must resolve at once when the backend is already back: subscribe to the change before checking the current state.

### Work

`work_for` returns a `Work<Self>` of items, each with a static name (shown by `msg stats`: a kebab-case noun for what runs, such as `events`, `logind-changes`). An item is the same item while its kind, name and key are; a new one starts, a gone one stops, a kept one takes its new parameters in place. Declaring one twice keeps the later declaration. Handlers are functions of the actor (`Self::x`); a closure must name its parameters' types and capture nothing.

| Kind | Handler | Notes |
|---|---|---|
| `source(name, poll_fn, h)` | `h(&mut self, T, ctx)` | `poll_fn: fn(&mut S, &mut Context) -> Poll<T>`; the waker lives in the actor's state. Poll fairly so one busy source cannot starve later items. |
| `stream(name, \|s\| &mut s.field, h)` | `h(&mut self, Item, ctx)` | any `PollNext`: `mpsc` receivers, `JoinSet`, `Mirror`, `Owners` |
| `every(name, period, h)` → `.on_stop(stop)` | `h(&mut self, ctx)` | wall-clock multiples, first tick at once, a new period in place |
| `every_with(name, key, period, params, h)` → `.on_stop(stop)` | `h(&mut self, &P, ctx)` | params in place; one item whose params are a set serves many targets with one read |
| `at(name, Option<Instant>, h)` | `h(&mut self, ctx)` | `None` declares nothing; a fired item waits for a new deadline |
| `at_wall(name, Option<SystemTime>, h)` | `h(&mut self, ctx)` | suspend-aware: ends at the wall-clock moment |
| `held(name, start, stop)` | `(&mut self, ctx)` each | every start that began gets its stop, at every end |
| `held_with(name, key, params, start, stop)` → `.on_update(u)` | start `(&mut self, &K, &P, ctx)`, stop `(&mut self, &K, ctx)` | new params restart it unless `on_update` takes them in place; a new key is a new item |
| `process(name, key, Process, h)` | `h(&mut self, &K, ProcessEvent, ctx)` | followed helper process, stopped off the actor |

A key or params of type `()` is left out of the handler (`held_with("agent", owner, (), …)` has `register(&mut self, owner: &OwnedUniqueName, ctx)`). `Work::described()` renders the items as text for table tests.

**Pure and quiet at rest.** Without counting windows that read, query or place anything, `work_for` declares only the sources that follow the backend. Verify it with a table test.

**Patterns:**

- **A read gates a follow:** `if demand.reads(View::FIELD) { work.held("follow", start, stop); }`. The start subscribes, then reads again and publishes. Keep a source that follows signals declared only while the held resource exists.
- **A rate:** `if let Some(rate) = demand.rate(View::FIELD) { work.every("tick", rate, Self::tick); }`.
- **Parameters that act:** `work.held_with(name, (), a.clone(), Self::placed, Self::gone).on_update(Self::placed)`; the update keeps the actor's memory, a new key would restart it. A handler reads the demand through `ctx.demand()`, so the actor keeps no copy.
- **State that goes stale** (a meter's last sample) is dropped in `on_stop`.
- **A process the actor restarts itself:** key the `process` item by a generation counter in the actor; bump it to replace the process and ignore events whose key is not current.
- **A thread of the actor's own** (audio) ends its channel by dropping the sender: a `stream` over an `mpsc` whose senders are all gone ends the run, as `Retry` with a warning. A `JoinSet` that is empty only waits.
- **An item whose start returns `Err` ends the run** (`Recovery` applies), as a bus name another agent holds needs.

### `Ctx`

| Call | Does |
|---|---|
| `publish(state)` | publishes once the handler returns; moves the state; an equal state wakes nobody |
| `update(\|s\| …)` | changes the state in place, copying once while the windows hold the old one |
| `published()` | the state published last |
| `demand()` | the joined demand the work was last reconciled for (empty in `start`) |
| `answer(&query, answer)`, `answer_of(&query)` | answers a query, reads an answer (`Snapshot::answer_of` too) |
| `fail(&query, failure)`, `failure_of::<R>(&query)` | fails a query that can fail, reads why as a `Failure<R>`; the last answer stays |
| `attempt()`, `begin_attempt::<View, _, _>(&action)` | the attempt of the action that runs, to end later (once per handler); an attempt the service began itself |
| `emit(event)`, `emitted::<E>()` | sends an event after the state; reads the emitted ones in a test |
| `spawn(fut, h)`, `spawn_in(lane, fut, h)` | runs a call on a task of its own and hands its result to `h` (a `FnOnce`) on the actor; `spawn_in` orders calls per lane and a newer one replaces one that waits |
| `detach(fut)`, `detach_in(lane, fut)` | the same for a call whose end needs no handler |
| `spawn_blocking(job, h)` | runs a job on the blocking pool, counted for the service |
| `Ctx::detached()`, `set_demand(d)`, `Ctx::settle(&mut actor, &mut ctx)` | for tests |

Spawned futures are `Send + 'static` tokio tasks: clone the `Connection` into them, never borrow the actor. A call that panics fails the run. Calls end with the run. A newer `spawn_in` call replaces one that waits, handler and all: where a later change reads what an earlier one left (a lease over a profile write), keep a queue in the actor and start each write with `ctx.spawn`.

**What runs where.** The actor never waits for a slow peer in a handler, unless the wait is bounded by a timeout and named in the module doc. User actions go out with `detach_in` or `spawn_in`, best-effort calls with `detach`. A held start may await a bounded read; one that waits for a person or an unbounded peer sends a call instead. A call result that is stale when it arrives (a restart in between) is dropped in its handler by tagging the call with what it was for.

### Demand

`demand.reads(View::FIELD)`, `demand.rate(View::FIELD) -> Option<Duration>`, `demand.placed::<A>() -> Option<&A>` and `demand.queries::<Q>()` (each query once) are available in `work_for` and, through `ctx.demand()`, in any handler. The order of `demand.queries` is the order of the join, not of typing. A query that is private text gets a `Debug` that shows a count only.

## Errors and recovery

One error enum per crate, with `thiserror`, and a `Recover` implementation that classifies each variant:

```rust
impl Recover for Error {
    fn recovery(&self) -> Recovery {
        match self {
            Self::Logind { source, .. } if absent(source) => Recovery::Unavailable,
            _ => Recovery::Retry,
        }
    }
}
```

- **`Retry`:** a transient failure; the service restarts after a capped exponential backoff.
- **`Unavailable`:** the backend is not there; the service is marked unavailable and restarts once `wait_for_backend` resolves. `Recover::reason` overrides the reason a config sees (`not configured`, `in use`, …) where the class and a refused access do not say it.
- **`Backoff`:** a work item's error backs off that item alone. Anywhere else it is `Retry`.
- **A panic** in a handler, a source or a work item is caught and treated as `Retry`; the next run starts from fresh state.
- **A refusal is not an error.** A handler of an action with an attempt that can't do what was asked returns `Err(Failure::new(reason, detail))`: the attempt fails and the run goes on. An error through `?` ends the run, and fails the attempt `unavailable`. `atria_dbus::failure(&error)` maps a D-Bus error to the shared reasons.
- **A daemon that answers a read with an error or too late** (`atria_dbus::timed_out`, not `broken`) is not an error: log it, leave the object out, ask again at the next change.

There is no fatal class: no service error may end the shell.

## The D-Bus kit

The kit is `atria_dbus` (its crate docs list it):

- **`Bus::connect(address)`** is a client connection, `Bus::serving(address)` the builder of one that also serves objects (`serve_at`, then `Bus::from_connection`); both set the 5 s method timeout.
- **`call_no_autostart(connection, destination, path, interface, method, &body)`** is the one way to make a call with `NO_AUTO_START` (a shell must not start a service the user stopped): zbus drops the connection's timeout for a call with flags, so the helper puts it back. `answered(future)` bounds a future of several calls.
- **Names and owners:** `Owners`, `wait_any` and `activate` follow a bus name and wait for it; `error_name`, `absent`, `broken`, `timed_out` and `failure::<Reason>(&error)` classify a `zbus::Error` for `Recover` and for an attempt's failure.
- **The caller and the session:** `own_session` is this process's logind session; `is_sandboxed` and `flatpak_app_id` say whether a caller is sandboxed; `Launcher` starts applications in scopes of the user's systemd.
- **`Mirror`** follows properties (a poll-shaped `stream`); `Lenient` reads `a{sv}` entries.

A `spawn = false` D-Bus handler never waits for a reply on the connection it serves.

## Naming

Names are public interface and follow [the library conventions](library-conventions.md#naming-and-shape). Exported names start with the global's singular and a capital (`NetworkSecretAgent`, `ClockParts`); `check_generated` refuses others. Callback, query and function names come from the type names in kebab case, so name the Rust type after the Slint name (`DaysInMonth` for `days-in-month`).

## The generated file

`ui/<name>.slint` is written from the service's definition and committed. A test compares the two:

```rust
#[test]
fn the_generated_file_is_the_committed_one() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
    check_generated(&Clock::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
}
```

Blessing rewrites the file; the test fails while the committed one differs ([testing](../testing.md#generated-files)). Doc lines inside the global are kept to 92 characters or fewer (they are indented by 4 and wrapped at 100). A global shared by several services has its file in the shared crate, blessed from a hand-built `Definition`; each service's test compares its own `Definition`'s `slint()` to that file.

## Registration

A built-in service is registered in `Shell::builder()`. A service of your own is registered from the binary's `main`:

```rust
let shell = Shell::builder()
    .service::<Counter>(())
    .config_dir(dir)
    .build()?;
shell.run()?;
```

- `service::<S>(config)` adds service `S` with its config; each start gets a copy. Its globals join the `@atria` library, each in its own file, so a config imports a global from `@atria/<global>.slint`. A name another service already declares makes `build` fail.
- `replace::<S>(config)` takes the place of the built-in service of the same name with other backends, as a test does. Whoever calls it decides what the service reaches: it is code in your binary, never read from the config or the environment.
- A service that needs the runtime (compositor lines, the lock state, a presentation callback) carries a `Ui` in its config and calls the platform through it: `request`, `watch_lock`, `after_presented(global)`. Build the config from a closure so a test passes a channel.
- Start `main` with `atria::run_helper()` for the services that start the binary as a helper, and install a `tracing` subscriber: the library installs none.

`examples/custom-service` is the whole path: the `Counter` service (`src/lib.rs`), its generated `ui/counter.slint`, a config that imports it (`config/shell.slint`), tests that check the config compiles only where the service is registered, and a headless test that runs the binary.

## Testing a service

Four kinds, each with an example in `crates/services/clock` or `crates/services/network`:

1. **Domain unit tests:** parsers, stores, state mapping. Keep this code pure.
2. **Handlers as plain methods.** Build the actor (or `start` it against a fake) with `Ctx::detached()`, call the handler, run its calls with `Ctx::settle`, then look at `ctx.published()`, `ctx.answer_of(&q)` and `ctx.emitted::<E>()`:

   ```rust
   let mut ctx = Ctx::detached();
   Clock.tick(&mut ctx);
   assert!((ctx.published().now - ClockState::current().now).abs() <= 2);
   ```

   These live in the crate's unit tests, since handlers and fields are private. A handler that reads the demand gets it from `ctx.set_demand(Demand::default().read(…).query(…))`. Leave the `LocalSet` out of unit tests (clippy's `large_futures`); a test that awaits needs none unless it spawns with `spawn_local`.
3. **`work_for` as a table:** demand in, `described()` out. Build the demand with `Demand::default().read(View::FIELD)`, `.read_every(View::FIELD, rate)`, `.place(Activity { … })` and `.query(Query { … })`:

   ```rust
   (Some(Duration::from_secs(1)), vec!["tick[()](1s, ())"]),
   ```

   Include the row with no demand: it lists the sources that follow the backend only.
4. **Integration on the runtime.** `Running::<S>::start(config)` from `atria-test-support` runs the actor on a `LocalSet` (wrap each test body in `LocalSet::new().run_until(…)`), against a fake on a `PrivateBus`. Act with `running.mailbox.act(Action { … })`, set the demand with `running.mailbox.demand(Demand::default().read(…).query(…))` (send all of it each time), and wait with `until(&mut running.snapshot, |state| …)`, `running.until_available()`, `running.reach(&Availability::…)` and `running.shutdown().await`. `running.event::<E>()` waits for the next event; `running.no_event()` waits until the actor has handled everything pending and fails if an event came, with no fixed sleep. `running.call(Action { … })` calls an action with an attempt as a window does and returns the attempt's key; `running.attempt_ended(&key)` waits for its end, and `value.failure::<Reason>()` reads why it failed. After `until_available`, call `snapshot.borrow_and_update()` before asserting that nothing changes: the first publish counts as a change.

**The definition's demand.** `Definition::demand(&demanded, …)` with `Demanded::read(View::FIELD)` and `demanded.call("Clock", "now-every", vec![Value::Number(1000.0)], 1.0)` maps the Slint use to the demand; test that a read and a rate ask give the demand you intend.

**Functions and queries through the definition.** `global.callable("name")` gives `Callable::Function(f)` (`f.call(&contexts, &args, scale)` with `let contexts = global.contexts()`; a function over the state answers from what `global.show_with(Some(&state), …)` showed last) or `Callable::Query(q)` (`q.pending_value()`, `q.answer(…)`).

**The view.** `Properties::of(&definition.globals[0], Some(&state))` gives what a window would see, by property name.

**Fakes.** A test serves a fake daemon on a `PrivateBus`, a `dbus-daemon` of its own that reads nothing from `/etc`; `stop` and `restart` keep the address, so a test covers the daemon going away and coming back. Shared fakes ([the list](../testing.md#fake-services)) are served the same way, with the controls a test needs; a test adds a control to the shared fake, never a second fake. A service whose backend is a directory or a socket takes its path from its config, and a test points it at a temporary one. Tests never reach the user's session or system bus, nor real `/proc` files where a fake path will do.

**`FakePlatform`** is the `Ui` platform for a service that locks, requests or watches: it records the calls, and `watch` keeps only the latest value, so a test that reports an unlock reports it by hand.

**What a test must also cover:**

- A daemon slower than the 5 s bus timeout: the fake delays its reply; the run stays available, the other daemon's part stays, and the part returns when a change asks again.
- Coalescing: actions sent back to back are replaced in the mailbox before the actor handles the first, so a test that needs the first to reach the peer waits for it before it sends the next.
- Timing claims keep their numbers (a 20 s call holds nothing up for more than 1 s; a stop takes under 100 ms); a quiet assertion uses a short `timeout` that must elapse.
- A test of the actor's restart drops both the actor and its `Ctx`, or a spawned call keeps a served connection alive.
- A thread-owning actor cannot use `until_*` on a paused clock: wait on `availability.changed()` without a timeout.

## Checklist

- [ ] The [cost rules](../performance.md#cost-rules) hold. `View` with `Project`; costly fields `rate` or `watched`; `Default` right before the first state; pictures through the view's context.
- [ ] One `Action` per callback, one `Query`, `Activity` or `Event` per surface item; arguments named `<row>-id` for a row's id.
- [ ] Anything that must outlive hidden windows is a `logic` activity.
- [ ] `#[service]` block: `start` publishes the first state, `work_for` declares only the backend's sources at rest, `wait_for_backend` uses the cause, actions are handled.
- [ ] Slow calls on `spawn_in`, `detach_in` or `detach`; what still awaits on the actor is bounded and named in the module doc.
- [ ] `ui/<name>.slint` blessed and committed; the test passes. A new built-in service ships what [testing](../testing.md#test-configs) lists.
- [ ] Handler-as-method, `work_for` table, definition-demand and generated-file tests; a test of the backend going away and returning.
- [ ] Public names called out as a public interface change in the commit.
