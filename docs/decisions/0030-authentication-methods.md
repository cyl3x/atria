# 0030. Unlocking offers several methods, one PAM service and one helper process each, in parallel

Status: accepted

## Context

A lock screen can be opened with a password, a fingerprint, a camera or a security key. PAM modules are not thread-safe, and some methods (a fingerprint reader) have no input to wait for.

## Decision

- A method is one PAM service and one helper process (`atria-lock-auth --method [--passive] SERVICE`). Methods run in parallel while the session is locked. The first success unlocks and ends the others.
- Methods come from `[atria.lock.methods.<id>]` in `settings.toml` ([0040](0040-one-runtime-key-in-settings.md)): `label`, `passive`, `pam-service`. Without any, there is one typed `password` method on the PAM service `atria-lock`. The methods are read once per process.
- **Typed methods** (the password) start on the first input: no helper, timer or deadline exists before it. The helper asks one line per question and takes one line per answer, so a stack that asks a code after the password is answered in turn. `Lock.prompt` and `Lock.answer(text)` keep the one-line password path; `awaiting` says the method waits at a later question. A conversation is bounded by 60 s, and after five wrong answers in a lock the next ones wait 30 s, doubling to ten minutes.
- **Passive methods** (fingerprint, face, key) run while the session is locked, whether or not a window shows them; `Lock.methods` is for showing their state. They restart on activity at least 2 s after the last start and 1.5 s after a stop, because a fingerprint daemon frees its claim late, and are exhausted after three refusals. A passive method answers every question with an error, so a stack that asks for typed text ends as a failure.
- **Passive stacks carry no `pam_faillock`**, in the file or any file it includes, because conversations nobody is at would count toward locking the password out. A method whose stack contains it is unavailable and never started.
- **Stopping a helper:** close its pipes, wait 500 ms, then SIGKILL its process group, so a program a module started in a session of its own (`pam_exec`, a camera script) ends with it.
- Passive methods keep running through a reload; the password path needs no window.
- Tests run real PAM modules through a confdir interposer in a test-only binary, with stacks that name the modules by absolute path.

## Consequences

- A method is added in the PAM configuration and in `settings.toml`; the service needs no code for it.
- Multi-factor lives inside one method's stack with sequential prompts.
- PAM's messages reach the config as notices, so a lockout reads correctly.

## Alternatives considered

- One conversation with an alternative: a second factor would need its own protocol.
- A client of the fingerprint daemon: PAM already speaks to it, and PAM stacks are the administrator's.

See [architecture](../architecture.md).
