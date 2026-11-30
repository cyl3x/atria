# Working on atria

How to approach a change in this repository. These rules bias toward caution over speed; for a trivial task, use judgment.

## 0. Priorities

When goals pull apart, in this order:

1. **Performance:** footprint, rendering and power, at rest, under load and in interaction. An open widget keeps a useful refresh rate; the shell returns to its rest cost once it closes. A claim needs numbers ([performance](../performance.md)).
2. **API usability:** a common job in a config (fade a window in and out, ask a service for a list) takes a few declarative lines. The runtime owns the plumbing; a config does not need flags, timers or ordering rules for a simple task.
3. **Simplicity of the code:** within those, the least code and the fewest concepts. Weigh what a contributor pays (a new crate, its binding, its tests) against a small gain.

## 1. Think before coding

**Do not assume. Do not hide confusion. Surface tradeoffs.**

- State assumptions explicitly. If something is unclear, stop, name what is confusing and ask.
- If several interpretations exist, present them; do not pick silently.
- If a simpler approach exists, say so. Push back when warranted.

## 2. Simplicity first

**The minimum code that solves the problem. Nothing speculative.**

- No features beyond what was asked.
- No abstractions for single-use code.
- No flexibility or configurability that was not requested.
- No error handling for impossible scenarios: make them unrepresentable ([coding](coding.md#types-and-api)).
- If 200 lines could be 50, rewrite them.

Ask: "Would a senior engineer say this is overcomplicated?" If yes, simplify. A dependency or a crate enters the workspace when the first piece of code needs it, not before.

## 3. Surgical changes

**Touch only what you must. Clean up only your own mess.**

- Do not "improve" adjacent code, comments or formatting, and do not refactor what is not broken.
- Match the existing style, even where you would do it differently.
- Mention unrelated dead code; do not delete it.
- Remove the imports, variables and functions that your change made unused.

The test: every changed line traces directly to the request.

## 4. Goal-driven execution

**Define success criteria. Loop until verified.**

- "Add validation" → write tests for invalid inputs, then make them pass.
- "Fix the bug" → write a test that reproduces it, then make it pass. A bug that needs a real session gets an end-to-end test with the kit ([testing](../testing.md#end-to-end-tests)). The test fails without the fix: revert the fix locally, run the test, restore.
- "Refactor X" → the tests pass before and after.
- "Make it faster" → measure before and after with the same procedure.
- "Add a feature" → its test config exists and its tests pass ([testing](../testing.md#test-configs)); a feature without one is not done.

For a multi-step task, state a brief plan with a check per step:

```
1. [Step] → verify: [check]
2. [Step] → verify: [check]
```

Strong success criteria let you loop independently; weak ones ("make it work") need constant clarification.

## 5. Verification

- **Run the checks.** `cargo clippy --all-targets -- -D warnings` and `cargo test` after a Rust change; `atria check --config DIR --deny-warnings` for every config you touched.
- **Check `.slint` diagnostics after every edit:** slint-lsp, `slint-viewer --check`, or `atria check` for configs and the library; `cargo check` for what Rust compiles.
- **UI work is not done until you have looked at a render.** Use the headless session or a screenshot of it ([testing](../testing.md#headless-session)) and review the render against the config's theme: colours, spacing, text not clipped.
- **Never test on the live desktop.** No windows popping up there, no synthetic input (wtype, wlrctl, swaymsg) into it, no screenshots of it: a test keystroke lands in whatever the user has focused. Tests never reach the user's session either (D-Bus, systemd, PipeWire): inject a fake, and only an `#[ignore]`d test may reach the session, cleaning up after itself.
- **A performance claim needs numbers** from the procedure in [performance](../performance.md), measured on a release build.
- **Report what is verified and what is not, plainly.** If a step was skipped or a test fails, say so with the output.

## 6. Comments

Comments follow the clean-code rules below, applied to code you write or change. Sweeping existing comments is a separate task, done only when asked (rule 3).

1. **Explain yourself in code first.** A comment that a better name would replace is a rename waiting to happen.
2. **Do not be redundant.** No comment that repeats what the code obviously does.
3. **No noise.** No `i += 1; // increment i`.
4. **No closing-brace comments.**
5. **No commented-out code.** Git has it.
6. **Keep the why.** Intent, constraints and non-obvious reasons stay.
7. **Keep warnings of consequences:** important side effects, ordering requirements, invariants.
8. **Keep legal and informative comments**, and TODOs with a concrete reason.

A comment is small and states a constraint or a reason the code does not show. It describes the code as it is, in the present tense, as if it had always been this way: never its history, never what it replaced, never a review discussion. Design history belongs in an ADR, if anywhere. A comment that cites a decision gives the reason in a few words, and the ADR only where the reasoning is long.

Before:

```rust
// check if the volume changed
if (new - old).abs() > 0.001 {
    // send the volume
    tx.send(new)?; // send to ui
} // end if
```

After:

```rust
// PipeWire sends no event for changes below its volume step, so a smaller write would wait forever
if (new - old).abs() > VOLUME_STEP {
    tx.send(new)?;
}
```

Rustdoc on public items follows [the coding guidelines](coding.md#documentation).

## 7. Communication

- **Call out public interface changes.** The public interface is the `@atria` library and its globals, the IPC requests and the CLI, the settings conversion, the lint names, and the NixOS and home-manager options. Say so whenever a change touches it. The Rust crates are unstable ([ADR 0006](../decisions/0006-public-interface-promise.md)).
- **No compatibility shims in 0.x.** A change to public interface breaks directly, without aliases or a deprecation period; it is still called out, marked `!`, and adds its entry to the [migration guide](../guide/migration.md) in the same pull request.
- **Commits are working, tested increments:** each one builds and passes clippy and its tests.
- **Conventional commits, the crate as scope:** `type(scope): subject`, imperative and lowercase. The scope is the crate's name without the `atria-` prefix (`core`, `wayland`, `framework`, `sway`, `audio`, …); the `atria` crate itself is `runtime`. A change outside the crates, or across several, has no scope. Types: `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `build`, `chore`. A breaking change to public interface gets `!` (`feat(framework)!: …`).
- **Subject only;** a body when the subject cannot carry what a reader needs. No trailers.
- **Keep docs current.** A change to the architecture, a decision or a procedure updates the matching page in `docs/` in the same change. A new decision is a new `docs/decisions/NNNN-<slug>.md` plus its row in the index `docs/decisions.md`; one that amends or supersedes another also updates that decision's row.
