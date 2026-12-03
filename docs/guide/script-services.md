# Script services

A service that needs no Rust can be a program. A global of your own that declares `out property <[string]> script` is a script global: a program fills it with JSON lines, and the global follows the rule of every service.

```slint
import { LayerWindow, ServiceAvailability } from "@atria/lib.slint";

export global Weather {
    // the program, with no shell of its own: `sh -c` here
    out property <[string]> script: ["sh", "-c", "while true; do echo '{\"temperature\": 21.5}'; sleep 60; done"];
    in property <bool> available;
    in property <ServiceAvailability> availability;
    in property <float> temperature;
    // a rate query: the same value as `temperature`, read at least this often
    pure callback temperature-every(interval: duration) -> float;
    // a query: the program answers it for each argument
    pure callback forecast(city: string) -> string;
    // a call
    callback refresh();
}

export component Bar inherits LayerWindow {
    namespace: "bar";

    property <string> berlin: Weather.forecast("Berlin");

    HorizontalLayout {
        Text {
            text: Weather.available ? @tr("{} °C", Weather.temperature-every(30s)) : @tr("no weather");
        }
        Text { text: root.berlin; }
        TouchArea { clicked => { Weather.refresh(); } }
    }
}
```

The global can sit in any file of the config: the runtime reaches every `export global` of the files `shell.slint` imports.

## When it runs

The program runs while a counting window reads one of the global's properties or queries one of its pure callbacks ([counting windows](concepts.md#counting-windows)). Reads from a `Logic` window count, so a script global that must keep running is read there. When nothing counts, the program's whole process group is killed, and it starts again from zero when something does.

A call to one of its other callbacks starts the program when nothing runs it, and the program gets the call. It then stops when nothing counts and the call has taken effect:

- **An interval program** stops once the run the call started has ended and its output is applied. Calls in a burst are all delivered, in order, by the runs that follow.
- **A followed program** stops 30 s after the last call, or when it exits by itself, whichever comes first. Any line it printed before or after the call is no sign of an answer, so a slow answer still arrives.

A call while the program runs for a read or a query is sent to it as it is, and changes nothing about when it stops. A call to a program that cannot start waits for it as any call to an unavailable service does, and is dropped when it doesn't. A change of `script` restarts it, and an empty `script` is not running. `script` and `script-interval` themselves are no reads.

`script-interval`, an `out property <duration>`, runs the program once at each multiple of the interval on the wall clock and on every call, instead of keeping it running. While nothing reads or queries its global it has no timer, and runs only for a call it is sent. A periodic program also runs at the fastest rate any window asks of a property, when that is faster than the interval.

## Lines out

Every line the program prints is a JSON object. Each key fills the `in` or `in-out` property of the same name (`-` and `_` alike), converted to its type as `settings.toml` values are; `null` fills nothing. A line with exactly the keys `answer` and `value` is the answer to a query, not state. A key with no such property, or a value of the wrong type, is skipped with one warning per key, and the next line still applies. `script`, `script-interval` and the callbacks cannot be filled. A property that the config binds to an expression keeps its binding.

A call to a hidden window that references a script global waits for the first line the program prints after it starts ([the call's wait](window-behaviour.md#a-call-or-an-action-holds-a-hidden-window)). Any line counts, `{}` included. So the program chooses: print the cached values, or `{}`, first and the window opens at once, then refresh; or print after the refresh and the window opens with fresh data.

## Lines in

The runtime writes one JSON object per line to the program's stdin:

| Line | When |
|---|---|
| `{"reads": {"temperature": 30000, "summary": null}}` | at start and whenever it changes, before the other lines of the same run |
| `{"call": "refresh", "args": []}` | a window calls a callback of the global that returns nothing |
| `{"ask": "forecast", "args": ["Berlin"], "id": 4}` | a counting window's binding queries, once per live set of arguments |

- **`reads`** holds every property a counting window reads. The value is the shortest interval in milliseconds that a window asks of it with `<property>-every(interval)`, or `null` when it is only read. A program computes what is read and skips what is not, so a costly value is computed only while someone reads it.
- **A rate query** `<property>-every(interval)` is declared as `pure callback <property>-every(interval: duration) -> T` for a property `<property>` of type `T` that the program fills. The runtime answers it with the property's current value at once, and the interval reaches the program in `reads`. A periodic program runs at the fastest interval asked.
- **A query** is a pure callback with a return value. The program answers whenever it can with `{"answer": 4, "value": "sunny"}`; the value is converted to the callback's return type as a property's is, so a struct is an object and a list is an array. Until the answer arrives, the query returns the default of its type, and a struct with a `pending: bool` field has it set. An ask that leaves the live set (the binding changed its arguments, the window hid) is forgotten with its answer, and a program that starts or restarts is asked every live query again. The ids are the runtime's and are not reused within a run. The arguments of a query are kept while it is live: pass no secret.
- **A call** is written as a line, after the `reads` line, to a program that runs; one that doesn't is started for it.
- **With `script-interval`,** each run gets the `reads` line, every live query and the calls since the last run on stdin, which is then closed; a new query or a call runs the program at once.

## Availability

A global that declares `available` (a `bool`) or `availability` (a `ServiceAvailability`) gets the service's, in the [usual values](reference/library/ServiceAvailability.md): while nothing counts it is `not-running`, while the program starts `starting`, and for a program that is missing `not-running`. While the program runs and is up, a line with `"availability": "not-configured"` (any value of the enum, `"available"` included) wins, and `available` is true exactly for `available`: a program that knows its backend is down says so. An unknown value is skipped with a warning.

## Problems at load

`atria check` reports these as errors:

- a `script` that is not a `[string]`, a `script-interval` that is not a `duration`, a property named `script…` and no `script`;
- a callback or property of type `image`: print a path and pass it to `Images.contain` or `Images.cover`;
- an `unavailable-reason`, which is not a script property (declare `in property <ServiceAvailability> availability` instead), or an `availability` of another type;
- a `<property>-every` that has no such `in` or `in-out` property, or whose signature differs from `pure callback <property>-every(interval: duration) -> T`;

## The limits

JSON lines, one object each. No images, no secrets (the `script` command line is visible in `ps`), and no high-rate streams: every line wakes the UI thread. A D-Bus server or a Wayland object is a Rust service ([service author's guide](../development/services.md)).

[`examples/features/script-service`](../../examples/features/script-service/shell.slint) has three script globals: one that ticks, one that echoes what the runtime writes, and one that answers a query.
