# Performance

A shell runs all day, so what it costs while nothing happens matters more than how fast it draws. atria wakes the machine zero times when nothing changes, draws its first frame before the services have connected, and keeps memory flat. A config can keep those properties or lose them. The budgets, the procedure and the benchmark's numbers are in [docs/performance.md](../performance.md).

## What wakes the shell

- **A service update.** Services publish changes, not samples, and a service works only for what counting windows read, query and place. A read in a bar costs all day; the same read in a window that starts hidden costs while it is shown ([services and demand](performance/services.md)).
- **A timer.** A `Timer`, a `-every` query or a `Source` with an `interval`. Rates are shared: windows join at the shortest, and sources align to the wall clock.
- **A frame.** While anything in a window moves, the window draws every frame ([frames and animations](performance/frames.md)).
- **A program the config runs.** A `Source` command, a script global or `Exec.run`: each run starts processes, and each printed line wakes the UI thread ([commands and scripts](performance/commands-and-scripts.md)).

## What a frame costs

A frame is the bindings whose inputs changed, run again, plus drawing: the GPU renderer draws the whole window, the software renderer the changed region. The cost follows what the window contains, not what moved: a bar of 1 150 items spent 1.2 ms a frame on the GPU renderer for the step of one scrolling title. So a window that animates anything wants its still parts cached and its constants outside the frame's bindings, and a window that animates nothing should draw nothing. `msg stats` gives each window's frames and their mean time.

## Demand and counting windows

A service works for what the windows that count read ([counting windows](concepts.md#counting-windows)). **Demand** in `msg stats` lists what each window reads, and **Service demand** who reads each service. Costly data in a window that starts hidden costs nothing while hidden.

## Memory per window

Every window instance is a surface with its own renderer state, its tree and a copy of every global; the compiled config grows with its items and bindings, per instance. A hidden window keeps its tree and gives its GPU state back. `msg stats` shows the heap and RSS each window added, `check --stats` the numbers per window kind before the config runs ([lists and memory](performance/lists-and-memory.md#windows)). A picture costs its size twice, as pixels and as a texture ([images](performance/lists-and-memory.md#images-and-icons)).

## Finding what costs

[Find what costs](how-to/find-what-costs.md) goes by symptom: CPU at rest, a window that keeps drawing, a costly service, a costly program, memory, a slow start.

## A checklist

- `atria check --deny-warnings` passes: the [lints](lints.md) find most of the rules (a timer in a hidden window, `animate width`, a `for` over a long list).
- `check --stats` shows no window you do not need.
- `msg stats --watch` on an idle desktop: no CPU, no climbing switches, frames of the last minute near zero, no row of **Helpers** whose RUNS climb.
- `msg stats --sample 60` on an idle desktop lists no suspects.
- **Demand** lists only what the shown windows really display.
- No `Timer` or program polls what a global publishes or an event announces.
- Counts and filters use `Lists`; long lists use `ListView`.
- What stands still next to an animation is cached; what an animation computes from constants is computed once.
- Opacity, clip and `changed` are used where nothing else does the job.

If idle cost is still high, [find what costs](how-to/find-what-costs.md#cpu-at-rest) goes through it.
