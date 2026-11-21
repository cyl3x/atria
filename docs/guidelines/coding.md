# Coding guidelines

Concrete rules for Rust and Slint in this workspace. The lints that enforce many of them are in `Cargo.toml` (`[workspace.lints]`) and `clippy.toml`; this page explains the intent.

## Panics

A shell that panics on the UI thread leaves the user without a desktop for a moment; a service that panics loses its state.

- **No `unwrap`, `expect`, `panic!`, `todo!`, `unimplemented!`, unchecked indexing or string slicing outside tests.** The workspace lints warn on them and CI runs Clippy with warnings as errors.
- **The only escape hatch** is `#[expect(clippy::expect_used, reason = "invariant: …")]` on the smallest possible scope, together with a test that proves the invariant. Never `#[allow]`: `expect` warns once the reason is gone, and a reason is required.
- **Anything from outside is untrusted:** the compositor, D-Bus, PipeWire, udev, config files, IPC clients, program output. Use `.get()`, `checked_*` and `saturating_*`, and `TryFrom`. Release builds wrap on overflow silently.
- **Prefer defaults and fallbacks to failures.** A missing config key takes its default, an unknown icon name falls back to a generic glyph, an unparsable value is logged and skipped.
- **Mutex poisoning:** use `lock().unwrap_or_else(PoisonError::into_inner)`. A restarted service that hits a poisoned lock would otherwise panic again in a loop.
- **C callbacks only send to a channel.** A panic that escapes an `extern "C"` function (PipeWire, libwayland) aborts the process.
- **`Drop` never fails and never blocks.** Cleanup that can fail is an explicit `async fn shutdown(self) -> Result<…>`.
- **`RefCell` borrows on the UI thread are short** and never held across a call into Slint: Slint can call back into our code.

## Errors

`thiserror` everywhere, and no `anyhow` ([ADR 0002](../decisions/0002-panic-unwind-and-recovery-classes.md)).

- **One error enum per crate**, not per function and not one for the workspace.
- **Variants carry their context as fields:** `#[error("reading {path}")] Read { path: PathBuf, #[source] source: io::Error }`. Avoid blanket `#[from]`, which drops the context you want in the log.
- **Display messages** are lowercase, without a trailing period, and do not repeat the source's message (the source chain is printed separately).
- **Errors are `Send + Sync + 'static`.**
- **Service errors say how to recover** by implementing `Recover` ([writing a service](../development/services.md#errors-and-recovery) has the classes). There is no fatal class for a service; fatal errors exist only on the UI thread, which the actor runtime does not supervise.
- **Log an error once, where it is handled,** with its source chain (`error_chain`). Not at every layer it passes through.
- **Never drop a `Result` silently.** `let _ = …` on a `Result` needs a comment on why the error does not matter.
- **Startup errors in `main`** are logged with their chain before exiting non-zero.
- **Config errors** report file, line and column and fall back to defaults.

## Async and threads

The thread model is in [the architecture](../architecture.md#threads).

- **Never block the services runtime.** Blocking calls go through `atria_core::spawn_blocking` (clippy disallows tokio's own, so `msg stats` counts every job); long-lived blocking loops (PipeWire) get a thread of their own. `std::thread::sleep` is a disallowed method.
- **Never block the UI thread.** No `block_on`, no synchronous D-Bus call, no file I/O beyond startup config. The one bounded exception is the clipboard's paste ([the platform](../development/wayland-platform.md#clipboard)).
- **Services to UI:** publish snapshots; the runtime hops to the UI thread through the event-loop proxy. UI to services: the actor's mailbox.
- **Cancellation:** one root `CancellationToken`, a `child_token()` per service. Wait for tasks through `TaskTracker` or `JoinSet`.
- **Only cancel-safe branches in a `select!` inside a loop:** channel `recv`, `watch::changed`, `JoinSet::join_next`, `StreamExt::next`. Not `read_exact`, `write_all` or `Mutex::lock`: pin those outside the loop.
- **Never hold a lock across `.await`.** Shared data uses `std::sync::Mutex` for short critical sections; an I/O resource gets an owning task you talk to with messages.
- **No hidden runtimes or threads.** Libraries that bring their own executor or reactor thread (async-io, zbus with default features) are configured onto tokio or avoided. Check with `ps -T -p <pid>`. Never `rt-multi-thread`.
- **A `spawn = false` D-Bus handler never waits for a reply on the connection it serves:** zbus's reader stops once the object server's queue is full, so the reply would never be read. Look things up over another connection, or send and refuse.
- **Large futures are boxed** (`Box::pin`); clippy's `large_futures` flags them.

## Services and state

The model is in [the architecture](../architecture.md#services) and the guide in [writing a service](../development/services.md).

- **The system is the source of truth.** On every change event, re-read the absolute value from the source and publish it. Never derive state by applying deltas.
- **Writes are absolute:** "set volume to 0.42", not "raise by 5 %". Compute the target from the latest snapshot, then let the change event confirm it.
- **The cost rules** (publish only changes, no polling where an event exists, work by use) are in [performance](../performance.md#cost-rules).
- **Bind expensive objects on demand** with RAII guards: a PipeWire node is bound while a widget shows it, a tray menu exists while it is open.
- **`work_for` is pure:** no side effects and no read of the clock.
- **Library types stay inside the service crate.** zbus proxies, PipeWire objects and the compositor's reply types never appear in a public signature; services expose plain data and actions.

## Types and API

- **Newtypes for ids** (`WindowId(i64)`, `NodeId(u32)`), never bare integers or strings that can be confused.
- **Enums instead of `bool` parameters** and instead of stringly-typed states.
- **Make invalid states unrepresentable** rather than checking for them at runtime.
- **`pub(crate)` by default.** A crate's public API is what other crates need, nothing more. Types in an associated type or a context must be `pub` and exported (`unreachable_pub` warns).
- **Every public type implements `Debug`.**
- **Plain data crosses threads:** structs and enums that are `Clone + Send`, with no library types. Serde's traits only where something serialises the type (a lease, a saved file, a wire format).

## Documentation

- **Every public item has rustdoc:** what it does, where it may be used if that is restricted (UI thread only, services runtime only), and its failure behaviour.
- **`# Errors`** lists when a `Result` is an error. **`# Panics`** exists only together with an `#[expect]`'d invariant. A function returning `Option` says when it is `None`.
- **Module docs** (`//!`) say what the module owns and what it does not.
- **Private code** gets comments only for the why ([behavior](behavior.md#6-comments)).
- **Intra-doc links** are checked (`broken_intra_doc_links` is denied).
- **Docs speak to the reader of the page:** a service's `///` docs go into the generated Slint file and speak to config authors ([the doc-comment rule](../development/library-conventions.md#naming-and-shape)).
- **Pages and module docs describe what is, in the present tense:** no "now", "no longer" or "was", and no reasoning a decision record holds.

## Slint

### Authoring `.slint`

- **Names and shapes follow [the library conventions](../development/library-conventions.md):** row keys are `id`, optional values `has-…`, fractions 0 to 1, spans `duration`, every list documents its order.
- **The library has no style.** A config themes through a global of its own (`examples/gnotria/{settings,theme,widgets}.slint` is one pattern), feature configs by [their own style](../testing.md#test-configs). No hex colours or magic sizes in the full examples' widgets, shadows and scrims apart. Sizes are in points.
- **Declare property direction:** `in`, `out` or `in-out` on everything that crosses a component boundary. The default is private.
- **`prop: expr` is a binding; `prop = expr` in a callback is a one-off assignment** that removes the binding. Assigning a bound property from Rust also removes its binding.
- **Bindings are pure.** Functions called from bindings are marked `pure`. Avoid `changed` callbacks where a binding does: they force eager evaluation, and feedback between them is undefined.
- **Logic and state live in Rust.** `.slint` renders and forwards events through callbacks. Host interop goes through exported globals.
- **Use layouts;** `x` and `y` are for overlays. `padding` and `spacing` exist only on layout elements. A repeated child that sizes itself from its parent creates a binding loop.
- **Animate `x`, `y`, `opacity` and colours,** not `width` or `height`, which re-run layout every frame.
- **Lists:** `ListView` for long lists (it creates only the visible rows); a plain `for` for short ones. Rarely shown subtrees go behind `if`.
- **Keep `opacity` and `clip` nesting flat;** each level adds a render pass.
- **Custom controls set `accessible-role`, `accessible-label` and `accessible-action-*`.** Tests find elements through them, and `accessible-id` is the test hook.
- **Text a person reads** goes through `@tr(…)`, never concatenated with `+`, in a config that is translated. Feature configs are not translated and may concatenate.

### Rust and Slint

- **Slint is UI-thread only.** Create components there; from other threads use the event-loop proxy (`invoke_from_event_loop`, `Weak::upgrade_in_event_loop`) and handle its `Err`.
- **Callbacks capture `as_weak()` handles,** never a strong one: that is a reference cycle that leaks the component.
- **Models are long-lived.** Keep one `Rc<VecModel<T>>` per list and mutate it with `set_row_data`, `insert` and `remove`, diffing first. Replacing the model, `set_vec` and `clear` rebuild every row.
- **Globals are per window.** Every window has its own copy of every global; the runtime links each service property's copies to one common property ([architecture](../architecture.md#publishing)).
- **`Image` is not `Send`.** Decode into pixels on a worker, build the `Image` on the UI thread, and cache.
- **The library is public interface** for configs: window types, globals, building blocks. Call out every change.
- **The runtime reaches a config by name** (slint-interpreter values). A service's globals and structs are generated from its Rust view, so its `ui/<name>.slint` is committed and never edited by hand; its `check_generated` test fails when the file is stale.
- **Only the runtime crate depends on slint-interpreter.** Services and the framework stay independent of how a config is compiled.

## Dependencies and workspace

- **Workspace dependencies live in the root `Cargo.toml`.** `default-features` is decided there; members only add features.
- **Dev-dependencies add no features, and a crate has no `testing` feature.** Cargo builds a crate again for every feature set, so a feature only tests turn on splits `cargo build`, `cargo test` and `cargo clippy` into separate artifact sets. The workspace dependencies carry the features tests need, and test helpers a crate shares are compiled always and marked `#[doc(hidden)]` with a doc line saying they are for tests. The exceptions are tokio's `test-util`, named in the root `Cargo.toml`, and a helper binary's test build, `atria-lock-pam`'s `test-confdir`.
- **A change to a vendored crate** is a patch in `vendor/patches/` ([ADR 0005](../decisions/0005-vendored-patch-series.md)), written so it could go upstream: a measured gain or a feature that cannot be had otherwise, a test that fails without it, and its proposal in the patch's message. A workaround in our own code that costs little wins.
- **Members use `[lints] workspace = true`.** A crate-level exception is a crate-root `#![expect(lint, reason = "…")]`; `atria-wayland` uses that for `unsafe_code`.
- **Every `unsafe` block has a `// SAFETY:` comment** and does one unsafe operation.
- **Commit `Cargo.lock`,** use semver ranges, and keep `rust-version` at the minor release of the Rust in `rust-toolchain.toml`: a stable release, never nightly. A bump changes both in one commit.
- **Features are additive.** Never gate public fields behind a feature.
- **Before adding a dependency,** check what it pulls in (threads, runtimes, C libraries) and whether a few lines of our own would do. `cargo machete` finds unused ones, `cargo deny` checks licences and advisories (GPL-3.0-or-later compatible).

## Logging

- **`tracing` everywhere;** only the binary installs a subscriber (journald, falling back to stderr).
- **Levels:** `error` a feature is degraded; `warn` a failure was recovered; `info` lifecycle only (start, ready, stop, milestones); `debug` one line per external event; `trace` per frame or buffer. Nothing private goes into a log line: a secret is never logged.
- **`#[instrument(skip_all, fields(…), err)]` on service entry points.** Never hold `span.enter()` across `.await`; use `.instrument()`.
- **Milestones** (process start, first frame, service available) are `info` events with timings; [performance](../performance.md) reads them.
- **Output goes through `tracing`:** `print_stdout` and `print_stderr` are denied; the CLI's stdout is an explicit `#[expect]`.

## Sources

- Rust API Guidelines: <https://rust-lang.github.io/api-guidelines/checklist.html>
- Effective Rust: <https://effective-rust.com/>
- The Rust Performance Book: <https://nnethercote.github.io/perf-book/>
- Clippy lints and configuration: <https://doc.rust-lang.org/clippy/>
- tokio topics (shutdown, testing) and the docs for `select!`, `spawn_blocking` and `JoinSet`: <https://tokio.rs/tokio/topics>
- tracing and tracing-journald: <https://docs.rs/tracing>, <https://docs.rs/tracing-journald>
- Slint reactivity, globals, models, debugging: <https://docs.slint.dev/latest/docs/slint/>
