# Calculator

A global of the `@atria` library, declared in `calculator.slint`.

Scientific calculation with units, by numbat (<https://numbat.dev>): `3 ft to cm`, `sin(30°)`,
`5 km / 20 min -> km/h`. No helper runs until a counting window's binding calls `result`: the
call is the request, and an expression nothing depends on any more is forgotten.

The evaluation runs in a helper process with its own memory limit, one expression at a time: the
expressions that wait for it are the ones some counting window still asks about, and one that
takes longer than half a second fails with the reason `timed-out`. A definition (`let`, `fn`)
lives for its expression only. There are no currency exchange rates, since nothing in the shell
touches the network.

## Queries

| Signature | Description |
|---|---|
| `pure callback result(expression: string) -> CalculatorResult` | The answer to `expression`: its value, once the helper has evaluated it.<br><br>Its attempt (`result-attempt`) is `busy` until then, and `failed` when the expression has no value for a reason: `invalid`, `too-long`, `timed-out`, or `unavailable` when the helper ended. An empty expression is `done` at once with no value. A binding that calls it with the text of a field asks about each text it passes through, and only the latest one is kept.<br><br>The answer arrives later: until it does, this returns one whose fields are all zero, empty or false. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback result-attempt(expression: string) -> CalculatorAttempt` | How the answer of `result` with the same arguments is: `waiting` while the service is unavailable, `busy` until it is answered, then `done`, or `failed` with the `failure`. Calling this asks the query too. |

## Use

```slint
import { Calculator } from "@atria/calculator.slint";
```

Shown in `examples/features/calculator`, `examples/cytria`, `examples/noctria`.

How-to: [An application launcher](../../how-to/launcher.md).
