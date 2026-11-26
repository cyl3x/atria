# Performance

The shell costs nothing while nothing happens, shows up fast, and stays small. Read this page for performance work and before making a performance claim; the procedure is the same for every number.

## Budgets

| Budget | Value | How it is measured |
|---|---|---|
| Idle wakeups | 0 over the idle window without events | context switches of every thread |
| Idle CPU | 0 ms over the idle window without events | `utime` + `stime` from `/proc/<pid>/stat` |
| Threads | 6 of ours at most (the UI thread, the services thread and its blocking pool, PipeWire, the lock's marker thread) | thread names in `msg stats` |
| Memory | PSS without the GL driver, per renderer ([the gates](#the-gates)) | `/proc/<pid>/smaps_rollup`, minus the GL driver's mappings |
| Time to first frame | tracked, not gated | milestone log: process start to first bar frame, config compile included |
| Interaction latency | tracked, not gated | trigger to first buffer of the surface it opens |

A budget is set from a release build measured in the headless session, with headroom for noise. A change that breaks a budget is a bug, or a decision with its own [ADR](decisions.md).

## Procedure

**Which build.** Numbers that are recorded come from `--release`: thin LTO, one codegen unit. `--profile release-quick` (no LTO, 16 codegen units) is for iterating: it builds several times faster, and it is valid for what does not depend on code speed or size: idle wakeups, idle CPU ticks, anonymous memory, the heap, and error-free logs. It is not valid for timings (the config compile and every latency), the binary's size, or file-backed PSS. `--profile profiling` is release with full debug info, for stacks: `RUSTFLAGS="$RUSTFLAGS -C force-frame-pointers=yes" cargo build --profile profiling`. The dev profile compiles dependencies at `opt-level = 2`, because the renderer and the Wayland stack are slow unoptimized.

**Where.** Always against the headless session's instance ([testing](testing.md#headless-session)), never by guessing a pid on the live desktop. The session's sway renders with pixman and its clients with llvmpipe, so memory and timing numbers describe software rendering; `headless start --gpu` renders on a render node for numbers that match a desktop. Say which in a claim, with the build and the machine described generically (cores, GPU or llvmpipe, output size and scale).

**Idle wakeups and CPU** for a running instance:

```sh
P=...   # the pid of the session's shell, as `headless -n NAME status` lists it; never one found by name
wakeups() { cat /proc/$P/task/*/status | awk '/ctxt/ { s += $2 } END { print s }'; }
cpu() { awk '{ print $14 + $15 }' /proc/$P/stat; }
w=$(wakeups); c=$(cpu); sleep 30
echo "wakeups: $(( $(wakeups) - w )), cpu ticks: $(( $(cpu) - c ))"
```

`headless measure [--idle S] atria …` does this against a shell it starts, with the first frames, the compile time, PSS and the threads. **Memory:** `grep -E '^(Pss|Pss_Anon|Pss_File)' /proc/$P/smaps_rollup`, or `atria msg stats`.

**A claim needs numbers**, measured before and after with the same procedure, on the same build.

## What the shell provides

- **Milestone log lines** at `info`: process start, first frame per surface, each service available, with the elapsed time.
- **`atria msg stats` and `atria check --stats`:** the shell's own numbers; [the guide](guide/performance.md#measure-first) says how to read them, and [the counters' cost](#what-the-counters-cost) is below.
- **`atria msg why <Global>` and `atria msg status`:** why a service runs and what it waits for, from what the shell already holds.
- **The build profiles** above.

Nothing here runs on a timer. The counters are plain integers; `/proc` and the allocator are read only for a request.

## The benchmark

`just test bench` (`headless bench`) is the end-to-end shell as a whole test, run for numbers, so that regressions show between commits. It reuses `start`, `fakes`, the idle window of `measure`, `atria msg stats --json` and `headless-input`. Use a release build (`cargo build --release`; `--bin PATH` for another), as the baseline does. `--gpu` renders the session's sway on the render node. The output is text, and JSON in `--json FILE`.

```sh
headless bench [--gpu] [--json FILE] [--idle S] [--rounds N] [--budgets FILE] [--baseline FILE]
headless bench --idle 50 --json report.json \
  --budgets tests/bench/budgets.json --baseline tests/bench/baseline.json
```

It starts a session of its own and makes these runs:

0. **A warm-up, thrown away:** `tests/configs/bench` and one round of the interactions below. llvmpipe compiles each shader the first time a window draws it and caches it on disk; a cold cache puts hundreds of milliseconds into every window's first open. After it the runs time the shell as on a machine that has run it before.
1. **`tests/e2e-shell`, undisturbed:** first frame and config compile from the log; after 3 s of settling, `msg stats` for the memory numbers (PSS, `[heap]` in use as the median of three reads a second apart, the heap the shell owns, and the per-window costs of heap and RSS at creation); then the calculator, the launcher and the application picker opened and hidden once; then an idle window (`--idle`, default 50 s, placed between two minutes' ticks of the clock) with context switches and CPU per thread; then `msg stats` for the demand hidden windows hold and for the threads, counted once the blocking pool's threads have ended. A window of the first two minutes stays out of 118 to 126 s of the shell's age: the end-to-end shell dims at 120 s without input.
2. **`tests/configs/bench`, with `WAYLAND_DEBUG=1`:** `--rounds` (default 10, at least 3) rounds of interactions, each timed from its trigger to the first buffer of a surface that was not mapped at the trigger, read from the Wayland trace (the client's commit, not the display's present). Triggers: an OSD (a volume change), a notification popup, the notification centre (`atria msg call`, with the CLI's process start), a popup panel (a virtual-pointer click) and a tooltip (its 500 ms delay is subtracted). The first value is the cold one, the second the median of the repeats. After every round, `msg stats` gives `[heap]` in use, anonymous RSS and threads; the growth is the lower median of the slopes between pairs of readings after the first ([the gates](#the-gates)).
3. **The end-to-end shell on two outputs** (scale 2 and 1), with an idle window of its own.
4. **The end-to-end shell reloaded** ten times (`msg reload`, 3 s apart): each reload compiles the config again and replaces every window, and what it leaves behind shows as growth. The first reload settles and is left out; the growth per reload compares the lowest of the next four readings with the lowest of the last four, five reloads apart (on llvmpipe the heap flips by a few MB between reloads; a flip only lifts a reading above the baseline, a leak lifts the lowest), and threads and windows after the last reload against after the first.

## The gates

`--budgets tests/bench/budgets.json` checks what is deterministic and exits 1 when a gate fails or the report lacks a number a gate asks for. The benchmark records the numbers below in one run. Limits for the software renderer (`llvmpipe`) and for a GPU are separate where memory differs.

| Gate | Limit | What it guards |
|---|---|---|
| idle wakeups, after opening and closing the text windows | 0 | a text field that keeps the focus in a hidden window blinks its cursor, two wakeups a second; the opens happen before the idle window |
| idle wakeups on two outputs | 0 | per-output windows and the outputs' own events |
| threads of ours | 6 | a dependency that brings a thread or a runtime |
| demand held by hidden windows | 0 | a hidden window counts for nothing: no polled read, ask or placed element |
| the panel's system tab open for 10 s | 300 wakeups and 60 ms CPU a second | the cost of a shown, polled panel |
| wakeups in the 10 s after the panel hides | 0 | the panel's work stops with it |
| PSS without the GL driver (`pss_own_mb`) | 135 MB (llvmpipe), 100 MB (GPU) | the shell's own footprint, not the machine's Mesa |
| heap the shell owns (compile plus windows) | 55 MB (llvmpipe) | the config's compiled size and the windows' creation heap |
| `[heap]` in use | 95 MB (llvmpipe), 46 MB (GPU) | a backstop 10 % over the local reading |
| PSS, owned heap and heap on two outputs (scale 2 and 1) | 140, 63 and 102 MB (llvmpipe) | per-output windows' cost |
| heap and anonymous RSS growth per round of opens | 512 kB and 4096 kB | a leak in the open and close of windows |
| heap and anonymous RSS growth per reload | 512 kB and 4096 kB | what a reload leaves behind; threads and windows after the last reload equal those after the first |
| GPU memory kept after windows opened and hid again | 8 MB | a hidden window releases its GPU state ([ADR 0038](decisions/0038-hidden-window-releases-gpu.md)) |
| the binary | 64 MB | code size |
| `pinentry-atria`, `atria-lock-auth` | 2.0 and 1.8 MB | the helpers stay small: they link what they need and nothing else |

**The tracked numbers** are first frame, config compile, PSS, heap, idle CPU and switches per second, and every latency, cold and repeat. `--baseline tests/bench/baseline.json` prints them against the baseline and marks `REGRESSED` where one is above baseline × (1 + relative) + floor; the tolerances (`timing` and `size`, each with `relative` and `floor`) are in the baseline's `tolerance` object. They never fail the run. A new baseline is a bench report (release, llvmpipe, the machine in `renderer` and `cores`) committed with the change that moves the numbers.

**The heap gates:**

- **The shell's own heap.** `[heap]` in use includes about 60 MB that is not the shell's (llvmpipe's blitter cache, Mesa, fontconfig), which hides a small leak in its spread. The gate on `owned_heap_mb` reads what `msg stats` reports: the compile's heap (`config.compile_heap`: each stage of a split first load adds its own growth from before the compile to after the trim) plus the windows' creation heap, less the first row, which carries the GL setup. It is read on one output and on two, with limits for llvmpipe only; the total `[heap]` is a backstop 10 % over the local reading.
- **`pss_own_mb`.** PSS divides a shared file page among the processes that map it. llvmpipe's `libLLVM` and `libgallium` are about 60 MB of shared files, so total PSS measures the machine: it halves when another process (a second headless session, the user's own sway on llvmpipe) maps them during the run. The report therefore records `pss_own_mb`, PSS minus what the GL driver's mappings hold (`libLLVM`, `libgallium`, `libGLX_mesa`, `libEGL_mesa`, the `*_dri.so` drivers and `libvulkan_*`): what the shell owns, which the gates and the baseline use. The total stays in the report as `pss_mb`.
- **Pinned inputs.** `bench` pins what moves the heap: `LP_NUM_THREADS=4` (llvmpipe's rasterizer threads follow the cores otherwise) and `MALLOC_ARENA_MAX=2`. The idle window is 50 s: a 30 s service cycle, or a 20 s window, would pass or fail by phase.
- **The growth gates** read the lower median of the slopes between every pair of readings after the first round of opens (ten rounds): the heap flips by a few MB between readings, which a statistic of neighbouring steps follows (two steps read 790 kB once), and the slopes between distant readings average out; a leak raises every slope.

## The baseline

From `tests/bench/baseline.json` (release build, the end-to-end shell with the fakes, llvmpipe, 16 cores):

| What | Value |
|---|---|
| first frame, config compile | 319 ms, 82 ms |
| PSS | 169.6 MB: 108.4 MB without the GL driver, 73.1 MB anonymous |
| RSS | 187.8 MB |
| `[heap]` in use, the heap the shell owns | 87.9 MB, 50.4 MB |
| threads of ours | 5 (`atria`, `lock-marker`, `pipewire`, `services`, `services-blocking`) |
| idle, 50 s | 0 wakeups, 0 ms CPU |
| the panel's system tab open, 10 s | 453 wakeups, 118.7 ms CPU; 0 wakeups after it hides |
| two outputs (25 windows) | PSS 174.9 MB (113.8 without the driver), heap in use 93.3 MB (56.2 owned) |
| latency, cold then repeat | notification centre 21.3 and 14.1 ms, notification popup 19.2 and 11.1 ms, OSD 10.3 and 8.2 ms, popup panel 6.1 and 6.5 ms, tooltip 3.5 and 3.1 ms |
| growth per round of opens | heap 118 kB, anonymous RSS 768 kB |
| growth per reload | heap 5 kB, anonymous RSS -97 kB |
| binary, helpers | 59.6 MB; `pinentry-atria` 1.4 MB, `atria-lock-auth` 1.2 MB |

## Cost rules

The one list of what a config and a service follow to stay inside the budgets (the code rules are in [the coding guidelines](guidelines/coding.md); [the guide](guide/performance.md) turns them into advice for config authors):

- **Work by use.** A service's costly work runs only while a counting window reads, asks or places something that needs it ([architecture](architecture.md#work-by-use-and-counting-windows)). A hidden window counts nothing: a config puts a read that must run while every bar is hidden in a `Logic` window, and a server or an agent in a `Logic` window as an activity.
- **No timers at rest.** No polling where an event exists; a value that can only be polled is read only while shown; a timer aligns to what it shows (a clock sleeps until the next minute). A service's `work_for` declares no timer without a reader, and a config's `Timer` is bound to `Surface.shown`.
- **Rates by ask.** A rate-driven property ticks at its default rate while read and at the shortest rate a binding asks (`Clock.now-every(1s)`); an animation that needs a faster value asks for it where it needs it.
- **Rendering follows frame callbacks.** Animations stop when frame callbacks stop; a hidden surface draws nothing and releases its GPU state; a window that draws a few frames a minute while nothing visibly changes is repainting for no reason (`LAST MIN` in `msg stats`).
- **Animate position and opacity, not size.** An animated height relayouts every frame: cytria's dropdown on the software renderer takes 10.6 ms a frame (p95 18 ms) with an animated height against 5.6 ms (p95 14 ms) with an animated `y`. The [`size-animated`](guide/lints.md#size-animated) lint warns.
- **Publish only changes.** A service publishes a whole snapshot each time, and an equal state wakes nobody.
- **Long-lived models are changed in place.** Replacing a model rebuilds every row.
- **Surfaces render with placeholders before services connect**, and the first frame compiles only the windows it needs; the rest of the config compiles after it.
- **Slow reads go to the blocking pool** through `atria_core::spawn_blocking`, which counts them per service; a recurring read above a few milliseconds is a suspect in `msg stats --sample`.
- **A large decode is trimmed.** After glibc frees a large buffer it raises its mmap threshold, so a decode of a wallpaper-sized picture leaves 110 to 125 MB freed but resident (measured with a 3840 by 2160 PNG and a 6000 by 4000 JPEG); one `malloc_trim` after a decode of 16 MiB or more returns it (`crates/services/icons/src/release.rs`).
- **No dependency that brings its own threads or runtime.** `ps -T -p <pid>` shows the shell's threads: the UI thread, the services thread, PipeWire, the lock's marker thread, the blocking pool for a few seconds after a blocking call, and in the headless session Mesa's llvmpipe threads.

## What the counters cost

Always on: an `Instant::now()` pair and a few integer additions per presented frame, an integer increment and a clock read per update that reaches the UI thread, two clock reads and three relaxed atomic additions per poll of a service's futures, and per blocking job two `Instant` reads, two `CLOCK_THREAD_CPUTIME_ID` reads and a few atomic updates. Per config load and per window created, two `mallinfo2` calls and a read of `/proc/self/statm`. Nothing runs on a timer, so the idle budget holds.

### Finding what uses CPU

```sh
atria msg stats --sample 60
```

asks twice, 60 s apart, with the shell idle, and prints each service's costs per minute, the process CPU next to what the services account for (polls, blocking-job CPU, UI apply) so unattributed time is visible, the busiest threads, and the suspects. The budgets are constants in `crates/runtime/atria/src/audit.rs`:

- a blocking job that recurs (at least 2 in the sample) with a mean wall or CPU time above 5 ms: a periodic read of that cost;
- more than 2 wakeups a second (polls plus jobs) for one service;
- more than 30 ms of CPU a minute (polls, job CPU, UI apply) for a service no shown window reads anything of;
- more than 30 ms of CPU a minute on the services threads beyond what the services' polls and jobs account for: a task a service spawned, or a library's thread.

`--sample` costs the shell nothing beyond two `stats` requests.

## Tools

| Question | Tool |
|---|---|
| Where does CPU time go? | `samply record`, `perf record -g` on a `profiling` build |
| Who allocates, what leaks? | `heaptrack`; DHAT for one code path |
| Why does it wake up while idle? | per-thread context switches (above), `perf trace -p`, `strace -c -f -p` |
| Does it repaint while idle? | `SLINT_DEBUG_PERFORMANCE=refresh_lazy,console`: nothing should print while idle |
| Which animation runs? | `SLINT_SLOW_ANIMATIONS=N` |
| What goes over Wayland? | `WAYLAND_DEBUG=1` |
| What goes over D-Bus? | `busctl --user monitor`, `busctl monitor` (system) |
| What is PipeWire doing? | `pw-top`, `pw-mon` |
| What do the GL draws look like? | RenderDoc; `GALLIUM_HUD=fps` on Mesa |
| How long does startup take? | milestone log lines; `hyperfine` for repeated runs |
| What makes the binary big? | `cargo bloat --release --crates` |
| Which threads exist? | `ps -T -p <pid>` |

**heaptrack** profiles a binary built in the same dev shell: its preload loads the shell's glibc, so a binary linked against another one dies in the dynamic linker and heaptrack then hangs. `atria check --config <dir>` is the whole config compile with no window and no GL context; `heaptrack_print --flamegraph-cost-type peak` attributes what the compile keeps.
