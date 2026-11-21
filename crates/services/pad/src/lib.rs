//! The pad service: game controllers for the shell's wheel and navigation, and desktop mode's
//! Wayland virtual pointer and keyboard.
//!
//! [`Pad`] is an actor on atria-core's runtime and publishes one [`PadState`] snapshot (the
//! controllers, the wheel, desktop mode); the keys and button presses go to the windows' handlers
//! as [`events`], since a snapshot can't carry a press. Controllers are read through evdev on the
//! services thread, with no thread of their own; `/dev/input` is watched with inotify, so a
//! controller plugged in is seen at once and nothing is polled. Timers exist only while something
//! is due. Its backends (the controllers, the compositor) are given at construction, and evdev's
//! types stay private: the state is plain data. The crate also owns the `Pad` global of the
//! `@atria` library: [`PadView`] is what it shows, and `ui/pad.slint` is generated from it.
//!
//! Buttons are named by their position on a `PlayStation` controller; the PS (guide) button only
//! opens the wheel, after 0.4 s, and nothing asks to hold it longer: held for seconds, it switches
//! a `PlayStation` controller off. Virtual devices (Steam Input's mirrors, other programs' virtual
//! controllers) are never read, else every press would arrive twice.
//!
//! # Notes
//!
//! - **Controllers through evdev:** the nodes `/dev/input/event*`, opened read-only and
//!   non-blocking and read through `AsyncFd` as `struct input_event`s. Opening a node and
//!   describing it (the ioctls and the sysfs lookups) is a counted blocking job, at the start and
//!   for every node that appears later, since opening can wake a suspended device: the watch is
//!   placed first, the directory listed, and the service is available once the nodes listed have
//!   been opened; nodes that appear meanwhile queue for the next job, and a node removed while its
//!   job runs is dropped when the job returns. A device is a controller when it reports
//!   `BTN_SOUTH`, `BTN_MODE` (the PS or guide button), `ABS_X`, and `ABS_Y`; a DualSense's motion
//!   sensors and touchpad are devices of their own and aren't.
//! - **The evdev crate, not ioctls of our own:** the probe (`EVIOCGBIT`, `EVIOCGABS`, name, `phys`,
//!   `uniq`), and `EVIOCGRAB` are ioctls, which only `unsafe` code can call. Through the evdev
//!   crate (Rust over nix and libc; no thread or runtime, its `tokio` feature off) the pad crate
//!   has no `unsafe`, and atria-wayland stays the only crate with any. It costs nix 0.29 beside
//!   the 0.31 others bring, and bitvec. The crate parses events itself, so a test's socket goes
//!   through the same parser as a node.
//! - **Events and state:** presses can't be snapshots, so the service tells them to the windows'
//!   handlers, as sway's bindings are. The controllers, the layout, the wheel with its stick, and
//!   desktop mode are the snapshot. The controllers are followed whenever the service runs, which
//!   is while a loaded window references `Pad` or declares one of its handlers: a hidden window's
//!   handler hears them, and no read of the view says so.
//! - **Grab:** `SetGrabbed { grabbed: true }` takes every controller with `EVIOCGRAB`, and those
//!   connected later, while the shell shows something they drive, so a game reading the node
//!   doesn't get the same presses; readers of the raw HID reports (Steam Input, SDL's HIDAPI
//!   drivers) still do. One another program has grabbed stays with it, logged. The grab outlives a
//!   restart of the service. Not handled: the grab stays while another session is in the
//!   foreground; following logind's `Active` would release it.
//! - **Work by use:** the virtual pointer and keyboard exist while a counting window places
//!   [`PadPointer`], and not while the session is locked (the lock states come through the UI
//!   thread's platform); where the D-pad, cross, and circle go is [`PadKeysToShell`], placed by the
//!   window that shows what the pad drives: the shell's `pad-key-pressed` while one is, the focused
//!   application's arrow keys, Return, and Escape otherwise.
//! - **Recovery:** a missing device directory, at the start or removed, is `Unavailable`;
//!   `wait_for_backend` watches its parent and resolves once it exists. An inotify watch that
//!   fails, and a directory that can't be listed, are `Retry`. A controller that can't be opened,
//!   read, or grabbed is logged and skipped. A node whose open fails because udev hasn't granted
//!   access yet is tried again at its next attribute change, also when that change arrives while
//!   the open job runs.
//! - **Permissions:** a user reads a controller's node only through systemd's `uaccess` tag,
//!   which gives the active seat's user (the greeter's user while the greeter runs) an ACL; the
//!   `input` group would open every keyboard. systemd 260's `70-uaccess.rules` tags
//!   `ID_INPUT_JOYSTICK` devices already; the NixOS module adds the rule too, so an older systemd
//!   works as well:
//!
//!   ```text
//!   SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_JOYSTICK}=="?*", TAG+="uaccess"
//!   ```
//!
//!   The file must sort before `73-seat-late.rules`, which applies the tag: a package in
//!   `services.udev.packages` with `lib/udev/rules.d/70-atria-pad.rules`, not
//!   `services.udev.extraRules`, which lands in `99-local.rules`, too late. Desktop mode needs no
//!   privilege: its devices are Wayland's, and reach the compositor's seat only.
//! - **Desktop mode through Wayland:** `zwlr_virtual_pointer_v1` and `zwp_virtual_keyboard_v1` on
//!   a connection of the service's own, made while `PadPointer` is placed and closed when it goes
//!   (`wayland.rs`); its queue is read on the services runtime through an `AsyncFd`, with no
//!   thread. The connection is the service's, not the UI thread's: the platform has no virtual
//!   devices, and the seat's keymap read and the close that waits for the compositor would block
//!   that thread. The first round trips (the globals, the seat's keymap) run on the blocking pool.
//!   The state machine's output stays evdev-coded events; each frame of them becomes the requests,
//!   a wheel step as `axis_source` wheel with `axis_discrete` for whole notches (15 units a notch,
//!   as libinput reports). A compositor without one of the two protocols, or without a seat,
//!   leaves desktop mode `Failed` with the reason `Unsupported` and the rest of the pad on; a
//!   connection that fails or doesn't answer within 5 s is `Other`. Ending the devices releases
//!   what is held, then waits for a `sync` before it destroys them (at most 250 ms): sway drops
//!   the `wl_pointer.frame` that ends a button release when the device is destroyed in the same
//!   batch, and a client acts on the button at the frame, so the button stayed down in the
//!   window.
//! - **The keymap:** the virtual keyboard uploads the keymap of the seat's own keyboard, read once
//!   from a `wl_keyboard` of the connection (`wl_keyboard.keymap`, which every client gets),
//!   through a sealed memfd, as the protocol requires before the first key; a seat without a
//!   keyboard gets a keymap of the six keys desktop mode sends (Up, Down, Left, Right, Return,
//!   Escape), the same keys in every layout. sway keeps one active keyboard per seat, so when the
//!   pad types after the real keyboard (or the other way round), every client with a keyboard is
//!   sent the keymap again and the new keyboard's modifiers: a client loses a modifier held on the
//!   real keyboard, and the layout group, until the real keyboard's next key, which brings its
//!   own state back. The seat's keymap doesn't avoid that, but a client never sees a keymap change
//!   meanwhile: the layout and the keysyms of the user's keys stay what they are, which a keymap
//!   of six keys would break for a key repeating on the real keyboard.
//! - **The feel:** a virtual pointer's motion skips libinput's default adaptive acceleration.
//!   `acceleration` in `machine.rs` applies that profile (flat from 70 to 400 px/s, rising by 1.1
//!   per 1000 px/s to a cap of 2 at about 1310 px/s, down to 0.3 for slower motion), so a full
//!   deflection moves 2800 px/s, not 1400. The profile is libinput's,
//!   from its source, not measured on a real controller, and a compositor configured with a flat
//!   profile for that device would give 1400.
//! - **Backends are explicit:** `Backends::system()` is `/dev/input` and the compositor of
//!   `$WAYLAND_DISPLAY`. The runtime's [`PadConfig::system`] reads `ATRIA_TEST_PAD_CONTROLLERS` (a
//!   directory of fake controllers' sockets, `Controllers::Sockets`) and the compositor from
//!   `WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR`; without the first it uses the machine's controllers.
//!   Where `ATRIA_TEST_HEADLESS` is set and the first is missing, or the display lies outside the
//!   session's directory, the service is unavailable, not configured: a test session must never
//!   open `/dev/input` or make a pointer on the user's desktop.
//! - **Handlers:** the events reach a config as handlers its windows declare, since a config can't
//!   implement a global's callbacks: `pad-key-pressed(PadKey)`, `pad-button-changed(PadButton, bool)`
//!   (every button the service reads: the twelve of a PlayStation layout plus `guide`, `start`,
//!   `select`, `l3`, `r3`; `guide` is reported and also opens the wheel when held), and
//!   `pad-wheel-changed(bool)`, which the runtime calls like IPC handlers: once in every kind of
//!   window that declares one, on the output with the focus for a per-output kind, and ignored when
//!   no window does; `pad-key-pressed` is also pressed as a key in the window that has the keyboard
//!   unless that window declares the handler or a handler returning `EventResult` accepted it.
//!   `pad-wheel-changed` is told when the wheel opens and when it closes, whatever closes it: the
//!   shell, its controller going away, a lock, or the service ending. A handler for the closing can
//!   land in another window than the opening when the focus moved, so a window that draws the wheel
//!   also follows `Pad.wheel-open`. While unavailable the global shows defaults, not the last
//!   state.

mod codes;
mod description;
mod devices;
mod error;
mod event;
mod machine;
mod pointer;
mod service;
mod state;
mod view;
mod wayland;

pub mod events;

pub use description::{Axis, Description};
pub use devices::Controllers;
pub use error::Error;
pub use service::{Backends, Pad, PadConfig};
pub use state::{
    Button, Controller, ControllerId, Desktop, DesktopFailure, Event, Key, KeysTo, Layout,
    PadState, Stick,
};
pub use view::{
    CloseWheel, PadController, PadDesktop, PadFailureReason, PadKeysToShell, PadPointer, PadView,
    SetGrabbed,
};
