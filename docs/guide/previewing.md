# Previewing a config

`headless` is a private sway that nothing on your desktop can see: its own display, buses and PipeWire. Use it to look at a config, click and type into it, without windows on your screen or keystrokes in your terminal. Never test a config by driving your live desktop.

The flake exports it as `packages.<system>.headless`, apart from the shell, so it is fetched only when wanted; a checkout's development shell has it on the `PATH`.

```sh
nix shell github:cyl3x/atria#headless             # puts headless on the path
headless -n preview start                         # the session; -n names it
headless -n preview fakes                         # fake NetworkManager, BlueZ, UPower, media players
headless -n preview spawn atria --config ~/.config/atria
headless -n preview shot /tmp/bar.png             # a screenshot of the session
headless -n preview run atria msg toggle panel    # msg must run inside the session
headless -n preview stop
```

Open `/tmp/bar.png` to see the bar. The session has PipeWire with a null output, so `Audio` has a sink; without `fakes`, services that talk to system daemons show as unavailable.

## Click and type

`headless input` sends keys and clicks inside the session only. Coordinates are logical, as sway reports them; a bar of 9 pt padding is about 39 px high:

```sh
headless -n preview input move 30 19 click        # click the volume at the left of the bar
headless -n preview input scroll -1               # one wheel notch up (positive is down)
headless -n preview input key Escape
headless -n preview shot /tmp/after.png
```

If a shot shows the old state, add `--wait 1`. The shell's log is `log/atria.log` in the session's directory, which `spawn` prints. `headless -n preview start --scale 2` makes a session at scale 2, and `--outputs 2` two outputs, which is how a `per-output` window is checked.

## A greeter

A config that uses `Greetd` is a login screen. Outside greetd it has no socket, so `Greetd.available` is false and its list of users and sessions is empty. In the headless session, `headless fakes` with the greeter scenario plays greetd and logind: a fake greetd on the session's `greetd.sock`, which every user logs in to with the scenario's password, and which logs the session it is asked to start.

```sh
headless -n greeter start
headless -n greeter fakes crates/testing/headless-fakes/scenarios/greeter.toml
headless -n greeter spawn atria --config examples/greeter
headless -n greeter shot /tmp/greeter.png
```

The scenario file is in a checkout of the repository. The users are the machine's, read from its passwd file, and the sessions from the `wayland-sessions` directories of the XDG data directories. Once the fake accepts a session, the shell quits, as it does under greetd.

## The same for tests

The session, the fakes and their scenarios, the input tool and what stays private are in the contributor documentation, [testing](../testing.md#headless-session).
