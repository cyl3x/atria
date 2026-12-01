# A key that opens a window or acts

A compositor key binding that toggles a window or calls a handler of the config.

```
# sway: the shell hears the binding without a process being started
bindsym $mod+d nop atria toggle launcher
bindsym $mod+Shift+Up nop atria call volume up 5
bindsym XF86AudioMute nop atria call mute

# any compositor
bindsym $mod+p exec atria msg call pick
```

```slint
import { Ipc, Logic, Shell } from "@atria/lib.slint";
import { Audio } from "@atria/audio.slint";

export component Handlers inherits Logic {
    // atria msg call volume up 5
    callback volume(direction: string, percent: int);
    volume(direction, percent) => {
        if Audio.has-sink {
            Audio.set-volume(Audio.sink.id, Audio.sink.volume + (direction == "up" ? 1 : -1) * percent / 100);
        }
    }

    // atria msg call mute
    callback mute();
    mute => { Audio.set-muted(Audio.sink.id, !Audio.sink.muted); }

    // a handler that answers later: `atria msg call pick` waits for the answer
    property <int> pending;
    callback pick() -> string;
    pick => {
        root.pending = Ipc.defer();
        return "";
    }
    callback chosen(string) -> string;
    chosen(name) => {
        Ipc.reply(root.pending, name);
        return "";
    }
}
```

- **`nop atria …`** in a sway binding takes what `atria msg` takes (`toggle NAMESPACE`, `show`, `hide`, `call NAME ARG…`) and sends it to the running shell without starting a process. Elsewhere use `exec atria msg …` ([compositors](../compositors.md)).
- **On Hyprland** the `event` dispatcher is the equivalent: it makes Hyprland send `custom>>atria call NAME`, and the backend hands `call NAME` to the shell, with no process.

  ```
  # hyprland.conf (hyprlang; Hyprland 0.54 to 0.56)
  bind = SUPER, Tab, event, atria call switcher-next
  ```

  ```lua
  -- hyprland.lua (0.55 and later; 0.57 reads only Lua)
  hl.bind("SUPER + Tab", hl.dsp.event("atria call switcher-next"))
  ```
- **On niri** a binding can only start a process, so it runs `atria msg`:

  ```kdl
  // config.kdl
  binds {
      Mod+Tab { spawn "atria" "msg" "call" "switcher-next"; }
  }
  ```
- **A handler is a public callback** a window declares, a `Logic` window included. `atria msg call NAME ARG…` calls every window that declares it; arguments are text, converted to the callback's parameter types. `atria msg list` shows what the shell offers. A handler of a `per-output` window runs in the window on the focused output.
- **A handler that answers later** calls `Ipc.defer()`, keeps the id, and answers with `Ipc.reply(id, value)` or `Ipc.fail(id, message)` from any later event. `atria msg call` waits, without a limit unless `--timeout` says so; `Ctrl-C` cancels it. A binding that starts no process has nobody to answer, so `defer()` returns 0 there.
- **A handler of a hidden window** reads current data, because a call counts the window's reads until the handler is done ([counting windows](../concepts.md#counting-windows)): a switcher's first call finds the windows. A handler that shows its window keeps the work running into the window's own count.
- **Handlers act, they do not query:** a service query belongs in a binding ([`query-in-handler`](../lints.md#query-in-handler)).
- **Names** spelled almost like an event of a global (`audio-volume-chnged`) are reported by [`event-unknown`](../lints.md#event-unknown); give handlers names that are not one letter off an event.

Reference: [`Ipc`](../reference/library/Ipc.md), [the command line](../reference/cli.md).
