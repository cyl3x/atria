# 0032. Secrets are wiped where atria holds them, and the pinentry and lock helpers are not dumpable

Status: accepted

## Context

The shell runs for days and the system keeps core dumps, so a passphrase left in freed memory can end up in one. Wiping needs volatile writes, which the `zeroize` crate keeps inside itself behind a safe API, so the workspace's `unsafe_code = "deny"` is not in the way.

## Decision

- One type, `atria_core::Secret`, holds a `Zeroizing<String>`, with a redacted `Debug`, no `Display`, no `Deref`, and a `Shape` (a callback takes it as a `string`). It serialises as a plain string for the pinentry socket. A secret never enters a state or a log.
- Every buffer our code fills with a secret is wiped when dropped, with its capacity reserved for the longest it can get, because a buffer that grows frees the previous copy unwiped. This covers the pinentry program's line reader and replies, the service's socket lines, greetd's request frame, and the lock helper's lines; polkit's helper gets the line straight from the `Secret`.
- A line from the shell to the pinentry program longer than 16 KiB is refused.
- The pinentry and lock helpers call `protect_memory` first: not dumpable, which also denies other processes of the user `ptrace` and `/proc/<pid>/mem`. They lock the pages of a buffer that holds a secret with `lock_pages`, not the whole address space, because `mlockall` counts every later mapping against `RLIMIT_MEMLOCK` and PAM could not load a module.

## Consequences

- Copies outside our reach stay: a toolkit's text input, kernel socket buffers, PAM, greetd and gpg-agent.
- `Secret`'s equality is not constant-time; it exists for commands that derive `PartialEq`, not for checking a password.
- Deserialising copies the text into a wiped buffer, but a deserializer's scratch buffer for an escaped string is not wiped.
