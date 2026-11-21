# Ipc

A global of the `@atria` library, declared in `window.slint`.

Answers an IPC call later. A handler (a public callback of a window, called by
`atria msg call`) that cannot answer at once calls `defer()`, keeps the id it returns, and
answers with `reply` or `fail` from any later event, in any window: a picker, a timer, a
service's state. The caller waits meanwhile, and the shell stays responsive.

The call ends without an answer when the caller leaves (Ctrl-C) or the window whose handler
deferred it goes away (a reload, an output that disappeared): the caller then gets an error,
and a late `reply` or `fail` for it does nothing. A handler that declares a return type
still returns something when it defers (`return "";`); the deferred answer replaces it.

Only calls from `atria msg call` can be answered later: a keybinding's `nop atria call`
has nobody to answer, and `defer()` returns 0 there. If several windows declare the handler and
defer, the first one's answer counts.

## Actions

| Signature | Description |
|---|---|
| `callback defer() -> int` | Defers the answer of the call being handled, and returns its id; 0 when nobody waits for an answer or no call is being handled. Call it inside the handler. |
| `callback reply(id: int, value: string)` | Answers the call with `value`, which the caller prints (nothing when it is empty). |
| `callback fail(id: int, message: string)` | Answers the call with an error, which the caller prints and exits non-zero for. |

## Use

```slint
import { Ipc } from "@atria/lib.slint";
```

Shown in `examples/cytria`, `examples/noctria`, `examples/features/chooser`, `examples/features/ipc-defer`.

How-to: [A key that opens a window or acts](../../how-to/key-binding.md).
