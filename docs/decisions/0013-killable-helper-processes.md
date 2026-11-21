# 0013. Work that can hang or leak runs in a helper process the service can kill, only while used

Status: accepted

## Context

The calculator evaluates numbat, which has recursive functions and lists, and whose parser is private: `fn f(x) = f(x)` or `sum(range(1, 1e9))` cannot be refused before it runs. It would hang, exhaust memory or overflow the stack, and in the shell that takes the desktop with it. A thread cannot be killed.

## Decision

- The evaluation runs in a helper process: the hidden subcommand `atria calculate` of the running binary, so its pages are shared and nothing extra is installed.
- The helper limits its own address space to 512 MiB (`RLIMIT_AS`), refuses an expression over 1000 characters (which bounds the parser's recursion), loads numbat's prelude once, and answers JSON lines. Each expression runs in a copy of the loaded context, so a definition never outlives its expression. Network features of numbat are off.
- The service drives it as a followed `Process` ([0008](0008-actor-service-model.md)): one evaluation at a time, the latest expression replacing a waiting one, and a 500 ms limit counted from the helper's `ready` line, after which the process group is killed, the answer is the failure `timed-out` and a new helper starts.
- The helper exists only while a counting window asks the calculator; at rest nothing runs.

## Consequences

- A runaway expression costs a restart of the helper, never the shell.
- The first answer after the helper starts waits for the prelude.
- The same shape applies to any future work that cannot be bounded in process.

## Alternatives considered

- A thread with a timeout: it cannot be killed.
- Refusing dangerous expressions before running: the parser is private and the language is Turing-complete in practice.
