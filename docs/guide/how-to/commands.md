# Running a command

To start a program, and to show what a command prints or a file holds:

```slint
import { ClickArea, LayerWindow } from "@atria/lib.slint";
import { Exec } from "@atria/exec.slint";
import { Source, SourceOutput, Sources } from "@atria/sources.slint";

export component Status inherits LayerWindow {
    namespace: "status";
    anchors: { top: true, left: true };
    background: #202020;

    // a command's output, read again every thirty seconds while this window is shown
    property <Source> updates: { command: "checkupdates | wc -l", interval: 30s };
    // a file, read again when it changes, with no polling
    property <Source> note: { file: "~/.cache/note", watch: true };
    property <SourceOutput> updates-output: Sources.output(root.updates);

    HorizontalLayout {
        spacing: 12pt;
        Text {
            text: @tr("{} updates", root.updates-output.text);
            color: white;
            ClickArea {
                // a program with arguments: no shell, so nothing needs quoting
                clicked-with(button) => {
                    if button == PointerEventButton.left { Exec.spawn(["foot", "-e", "sudo", "pacman", "-Syu"]); }
                    if button == PointerEventButton.right { Sources.refresh(root.updates); }
                }
            }
        }
        Text { text: Sources.output(root.note).text; color: #bbbbbb; }
    }
}
```

**Adapting it**
- To start a program, call `Exec.spawn(["prog", "arg"])`: no shell, so nothing needs quoting. Text from outside (a window title, a notification) goes in as an argument, never into a command line.
- To run a shell line, use `Exec.shell("…")`.
- To know how a command ended, run it with `Exec.run(id, command)` and read `Exec.run-attempt(id)` and `Exec.result(id)` in a binding before the command ends, or the result is not kept.
- To start an application from its entry, use `Applications.launch` ([a launcher](launcher.md)).
- To read a command or a file, keep a `Source` in a property and call `Sources.output` on it in a binding. Give it an `interval` to read again, `watch` to follow a file without polling, `follow` to take every line of a running command, and `input` for a secret.
- To read it again now, call `Sources.refresh` with the same source.
- For several values from one program, a typed result or a service of your own, write [a value from your own program](script-service.md).

**Traps**
- Call `Sources.output` in a binding, not in a handler ([`query-in-handler`](../lints.md#query-in-handler)).
- Call it with an equal source each time: a source that differs in any field is another.
- `/proc` and `/sys` don't announce changes: `watch` needs an `interval` there.

Reference: [`Exec`](../reference/library/Exec.md), [`Sources`](../reference/library/Sources.md), [`Source`](../reference/library/Source.md), [`ExecResult`](../reference/library/ExecResult.md).
