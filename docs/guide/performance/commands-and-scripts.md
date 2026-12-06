# Commands and scripts

A [`Source`](../how-to/commands.md) command, a [script global](../script-services.md) and `Exec.run` run programs, and a program is what most often costs at rest. Each run forks and executes `sh` and then every tool in the line, whatever it prints. A line of three tools in a pipe is four processes.

Measured in configs that filled gaps with programs:

- `sh -c "hyprctl -j devices | jq …"` every 2 s, for two lock keys: 0.69 G instructions per 20 s and 0.38 s of CPU per minute, with 3.2 wakeups a second, in a config that otherwise slept.
- A loop that forked `sleep 0.5` to read one file: 394 M instructions per 20 s. The same loop waiting inside the shell: 11 M.
- `ls` every 10 s for a folder's file list, `hyprctl` and `cat` polls: the largest cost of the config at rest.

`msg stats` shows the programs: **Helpers** has one row per `Source` command, one per script global and one for all `Exec.run` calls. The columns are HELPER, KIND (`source`, `script`, `exec`), RUNS (processes started), RUNNING, LINES (printed) and CPU, the CPU of the program and the programs it started. `--watch` shows runs, lines and CPU per second, `--sample 60` per minute. The log names a row once when it starts 30 programs in a minute or prints more than 60 lines a second for 5 s. A row whose RUNS climb at rest is a poll; [find what costs](../how-to/find-what-costs.md#a-costly-program) goes through it.

## Rules

- **Follow events, don't poll.** Where a source announces change, one program that waits costs nothing between events. The recipes below follow a folder and a D-Bus signal; a compositor's event socket (`socat`), `pactl subscribe` and `udevadm monitor` work the same way. Follow only what no global publishes: a program that repeats `Audio` or `Hyprland` costs a process for nothing. A gap where nothing announces (a sysfs LED) keeps a poll: make it one loop that forks nothing, such as bash's `read -t 0.5 -u 9` on a pipe held open with `exec 9<> <(:)`.
- **One long-lived program, not a pipeline per interval.** A followed script global starts once; an interval runs the whole line again each time.
- **Print on change.** Every line wakes the UI thread ([limits](../script-services.md#the-limits)): compare with the last value before printing, and keep a stream's rate low.
- **A file is not a command.** `Source { file: "~/.cache/note", watch: true }` is read by the shell, with no process, when the file changes; `command: "cat …"` starts two. `/proc` and `/sys` don't announce changes: `file` with an `interval` still starts none.
- **Pipes buffer.** A tool in the middle of a pipe holds its lines until it has a block: `grep --line-buffered`, `jq --unbuffered`, `sed -u`.
- **Pass outside text as arguments,** never into the command line ([a command](../how-to/commands.md)).

## Recipes

Each is a script global that prints a JSON line when something changed. A script global runs while a counting window reads it and stops when none does ([when it runs](../script-services.md#when-it-runs)). The window below reads both:

```slint
import { LayerWindow } from "@atria/lib.slint";
import { Wallpapers } from "wallpapers.slint";
import { Thing } from "thing.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";
    anchors: { top: true, left: true, right: true };

    HorizontalLayout {
        Text { text: @tr("{} wallpapers", Wallpapers.files.length); }
        Text { text: Thing.event; }
    }
}
```

**A folder's file list,** current with `inotifywait` (inotify-tools) and `jq`. It lists once, then again for each change.

```slint
// file: wallpapers.slint
import { ServiceAvailability } from "@atria/lib.slint";

export global Wallpapers {
    out property <[string]> script: ["sh", "-c", "dir=$HOME/Pictures; list() { ls -1 \"$dir\" | jq -Rsc '{files: split(\"\\n\")[:-1]}'; }; list; inotifywait -m -q -e create,delete,moved_to,moved_from \"$dir\" | while read -r _; do list; done"];
    in property <bool> available;
    in property <ServiceAvailability> availability;
    in property <[string]> files;
}
```

**A D-Bus signal,** followed with `dbus-monitor` (`gdbus monitor --dest NAME` is the same with a line per signal and two header lines). The match rule keeps the bus from sending anything else; `sed` turns each signal's header line into a JSON line.

```slint
// file: thing.slint
import { ServiceAvailability } from "@atria/lib.slint";

export global Thing {
    out property <[string]> script: ["sh", "-c", "dbus-monitor --session \"type='signal',interface='org.example.Thing'\" | sed -un 's/.*interface=org.example.Thing; member=\\(.*\\)/{\"event\": \"\\1\"}/p'"];
    in property <bool> available;
    in property <ServiceAvailability> availability;
    in property <string> event;
}
```

Each reads the state once when it starts, so the window has a value before the first event.
