# Find what costs

To find what a shell spends, by what you see. The shell has its own meters; no profiler is needed.

```sh
atria msg stats              # the running shell, once
atria msg stats --watch      # every second, with each cost per second
atria msg stats --sample 60  # audit: a minute of rates, and what is over the idle budgets
atria msg stats --json       # for scripts
atria msg why Network        # why one service runs, and its work
atria check --stats          # a config that is not running: no display needed
```

`msg stats` prints the process and its memory, CPU by thread, what the last config load cost, the **Windows**, what they read, query and place (**Demand**), the services, what counting windows use of each (**Service demand**), what each service cost, **Helpers** (the programs the config runs) and the caches. An excerpt:

```text
Windows   HEAP, RSS: what creating the window and its GL context added
  NAMESPACE  KIND  OUTPUT      STATE  SIZE         HEAP       RSS  FRAMES    MEAN      MAX  LAST MIN
  bar        Bar   HEADLESS-1  shown  1920x39  +23.5 MB  +10.8 MB       3  6.7 ms  16.2 ms         3

Demand   what the windows read, query and place of the services
  WINDOW          DEMAND
  bar@HEADLESS-1  Compositor.workspaces
```

## CPU at rest

Run `msg stats --watch` and touch nothing: CPU and context switches under **Process** must stay put. If they climb, `msg stats --sample 60` names the suspects: a blocking job that recurs and takes more than 5 ms, more than 2 wakeups a second for one service, more than 30 ms of CPU a minute for a service no counting window uses, CPU on the services' threads that no service accounts for. The budgets are for an idle shell; during use a service that works is listed. Timers are wakeups too: a `Timer` not tied to `Surface.shown`, an `-every` query for a short interval, a `Source` with an `interval` that a shown window draws. Then follow the symptom below.

## A window that keeps drawing

**Windows** counts frames. A window with frames in the last minute while nothing visibly changes has an animation or a `Timer` running, or a binding that changes every tick. `SLINT_DEBUG_PERFORMANCE=refresh_lazy,console atria` prints a line per redraw; an idle shell prints none. Usual causes and fixes: [frames and animations](../performance/frames.md), [`timer-while-hidden`](../lints.md#timer-while-hidden).

## A costly service

- **Updates** of a service that climb while nothing changes: the service publishes the same state again; report it.
- **Service costs:** polls and their time are the service's own code on the services thread; jobs are its blocking reads and writes, with CPU (kernel time included) and wall time; UI apply is the UI thread applying its updates to your windows. Numbers that grow while nothing is shown are the service to look at.
- **Demand** and **Service demand** say who asks for it, and `msg why <Global>` says why it runs and what work it has. A bar's read is demand all day: move the data into a window that starts hidden, or stop showing it ([services and demand](../performance/services.md)).
- A suspect job named `system` is a sensor read: some hardware sensors take tens of milliseconds of kernel time. Select the sensors you show (`System.sensors(…)` with a name, not `*`).
- The journal's `a poll held the services thread` names a service whose own code kept the others waiting for over 50 ms, at most once a minute. With `cpu_ms` close to `poll_ms` it computed; with much less it waited for a blocking call or for memory paged back in. What happened then usually points to the cause.

## A costly program

**Helpers** has a row per `Source` command, script global and (one row for all) `Exec.run`: RUNS started, RUNNING now, LINES printed, CPU of the program and what it started. At rest:

- RUNS that climb are a poll, and each run starts every tool of the line.
- LINES that climb are a stream, and each line wakes the UI thread.
- CPU with few runs is the program itself.

The log (`warn`) names a program that starts 30 runs in a minute or prints over 60 lines a second. `--watch` shows the three per second. The fixes are in [commands and scripts](../performance/commands-and-scripts.md): follow an event, print on change, read a file with `Source.file`.

## Memory

**Windows** gives the heap and RSS each window added; **Config** (compile time, components, items, bindings, repeaters) is the size of what the config compiled to, and memory grows with it per window instance. `check --stats` prints the config block and a heap and RSS row per window kind, measured on the software renderer, so it names the heavy window before the config is installed; the OpenGL cost of a running shell comes on top. The rules: [lists and memory](../performance/lists-and-memory.md#windows).

## A slow start or a slow open

**Config** has the compile time, and `msg stats --json` the `first_frame_ms` of each window. A first frame that takes seconds with a long list is usually a row that counts or searches the whole list; a slow start is a config that compiles everything before its first frame. The rules: [lists and memory](../performance/lists-and-memory.md).

Reference: [`atria msg`](../reference/cli.md), [IPC `stats`](../reference/ipc.md); [performance](../performance.md) explains the costs.
