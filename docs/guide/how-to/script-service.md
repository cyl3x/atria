# A value from your own program

To show a value that a program of yours computes, without writing Rust, declare a global that names the program and read it like any service. The program prints JSON lines, and each key fills the property of the same name ([script services](../script-services.md) has the protocol).

```slint
import { LayerWindow, ServiceAvailability } from "@atria/lib.slint";

// a program that keeps running and prints a line when the value changes
export global Ticker {
    // `sh -c` here: the program has no shell of its own
    out property <[string]> script: ["sh", "-c", "n=0; while true; do n=$((n+1)); printf '{\"count\": %s}\\n' \"$n\"; sleep 1; done"];
    in property <bool> available;
    in property <ServiceAvailability> availability;
    in property <int> count;
}

// a program that runs once at each multiple of the interval and exits
export global Load {
    out property <[string]> script: ["sh", "-c", "printf '{\"one\": %s}\\n' $(cut -d' ' -f1 /proc/loadavg)"];
    out property <duration> script-interval: 5s;
    in property <bool> available;
    in property <ServiceAvailability> availability;
    in property <float> one;
}

export component Bar inherits LayerWindow {
    namespace: "bar";
    anchors: { top: true, left: true, right: true };
    background: #202020;

    HorizontalLayout {
        padding: 6pt;
        spacing: 12pt;
        // the program runs while this window is shown and reads its global
        Text { text: Ticker.available ? @tr("ticks: {}", Ticker.count) : @tr("(unavailable)"); color: white; }
        Text { text: Load.available ? @tr("load: {}", Load.one) : @tr("(unavailable)"); color: white; }
    }
}
```

**Adapting it**
- To fill more properties, print more keys in the same line. A key fills the `in` property of the same name (`-` and `_` alike); a key with no property is skipped with a warning.
- To run the program only now and then, set `script-interval`: it runs at each multiple of the interval, and on every call.
- To show the value while the program starts, print the cached value or `{}` first, then refresh.
- To answer a query or take a call, declare a `pure callback` or a `callback` on the global; the program reads them as lines on its stdin ([lines in](../script-services.md#lines-in)).
- To keep the program running while nothing is shown, read its global in a [`Logic` window](logic-without-a-window.md).
- To tell that the program is not there, bind to `available`, or show `availability` ([availability](../script-services.md#availability)).
- To read a single command or file, use [a command](commands.md) instead.

**Traps**
- The program runs while a counting window reads or queries its global; when nothing counts, its process group is killed and it starts again from zero. A call starts it too, and it stops again once the call has taken effect: an interval program after its run, a followed one after it has printed and paused, or after 30 s.
- Every line wakes the UI thread: no high-rate streams, no images and no secrets (the `script` command line shows in `ps`) ([the limits](../script-services.md#the-limits)).
- `atria check` reports a malformed `script` or `script-interval` as an error ([problems at load](../script-services.md#problems-at-load)).

Reference: [script services](../script-services.md); the example [`examples/features/script-service`](../../../examples/features/script-service/shell.slint).
