# 0031. The Polkit agent and pinentry relay the system's own helpers; a request nobody shows is cancelled

Status: accepted

## Context

An authentication agent answers requests that grant privilege, in the user's session. It must hold no authority of its own: a bug in a config's dialog must not be able to authorise anything.

## Decision

- **Polkit.** The `Polkit` service registers as the session's authentication agent while a `Logic` window places `PolkitAgent`. Only polkitd may call the agent. Authentication runs in polkit's own helper (the socket-activated one, or the setuid `polkit-agent-helper-1`), which asks PAM and reports success to polkitd itself. The agent starts the helper, relays PAM's questions to the config and the answers back; nothing it says authorises anything. No password is ever checked here.
- **Pinentry.** gpg-agent runs `pinentry-atria`, a small program that speaks Assuan to it and relays to the running shell over a socket in the shell's runtime directory, mode `0600`, served to the same user only. The `Pinentry` service listens while a `Logic` window places `PinentryAgent`. The program says hello and waits for the welcome before it reads anything of gpg-agent's conversation, so when no shell listens (no socket, or no agent placed) nothing has been consumed and the program falls back to another pinentry or refuses.
- **A request nobody shows is cancelled.** A polkit helper starts only after a window that shows the global presented a frame (PAM must not wait behind a dialog nobody sees), and a request that no window shows for five seconds is cancelled with its queue. A pinentry request that waits when the agent stops being placed is refused. A request under this shell's own lock waits for the unlock.
- **Secret Service first.** When gpg-agent allows an external cache, pinentry asks the Secret Service (`org.gnupg.Passphrase`, attribute `keygrip`) before showing a dialog: only for a passphrase request, only with no repeat and no error, presence checked within one second, and a locked store unlocked through its own prompt. The user may store the answer. The lookup runs on a task of its own, so other requests and cancels are served meanwhile, and a program that leaves ends its lookup.

## Consequences

- A hung or buggy dialog can cancel a request but cannot approve one.
- The Secret Service session is `plain`, so the secret crosses the session bus unencrypted, which any process of the user could ask for as well.
- A polkitd that restarts ends every request and is registered with again.

## Alternatives considered

- A pinentry as a deferred IPC call: every config would translate a request of a dozen texts from string arguments, and the service has the typed state.
- Checking the password in the agent: it would become an authority.

See [services](../development/services.md).
