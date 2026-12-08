# The Wayland platform

> Read this when working on `crates/runtime/wayland/`, or on anything about surfaces, rendering, scaling or input.

`atria-wayland` implements Slint's `Platform` and `WindowAdapter` on smithay-client-toolkit (sctk) and Slint's software renderer, or with `--renderer gpu` EGL and Slint's FemtoVG renderer ([ADR 0023](../decisions/0023-own-layer-shell-backend.md), [ADR 0044](../decisions/0044-software-renderer-by-default.md)). It owns the Wayland connection and everything on it. It does not know what a window shows or when: that is [the framework's](../architecture.md#crates). Compositor state (windows, workspaces) comes from the compositor's service. Slint's own backend documentation (`docs/development/` in its repository: window backend integration, the input event system, animation internals) is the reference for what the platform must do.

## Compositor requirements

| Protocol | Needed for |
|---|---|
| `wlr-layer-shell` | every layer surface: required (missing on GNOME's Mutter, Weston and cage) |
| `wp_fractional_scale_v1` with `wp_viewporter` | fractional scale; integer buffer scale without them |
| `wp_cursor_shape_v1` | the cursor shape; the compositor's cursor stays without it |
| `zwp_idle_inhibit_manager_v1` | idle inhibition |
| `ext_background_effect_manager_v1` | blur behind a window |
| `xdg_activation_v1` | tokens for the applications a launcher starts; a request is answered with no token without it |
| `zwlr_output_power_manager_v1` | which outputs are powered off; none counts as off without it |
| `ext_session_lock_manager_v1` | lock screens |
| `xdg_wm_base` | popups and toplevels; without it Slint draws a `PopupWindow` inside its window and `Handle::set_toplevel` fails |
| `zxdg_decoration_manager_v1` | a toplevel's request of who draws its frame |
| `wp_presentation` | presentation feedback; a frame callback stands in without it |
| `wl_touch` | touch input |
| `wl_data_device_manager` | the clipboard, drops into windows and drags out of them; version 3 for the actions of a drop, and a source of an older version is taken as copy only; without version 3 a `DragArea` drags inside its window |

## Event loop

The UI thread runs a calloop loop started through Slint: `WaylandPlatform` implements `Platform::run_event_loop`, so `slint::run_event_loop_until_quit()` runs it, not `run_event_loop()`, which ends when the last window is hidden (the compositor causes that by closing the last surface). Each iteration:

1. Slint's timers, animations and `changed` handlers.
2. The requests the windows queued: show, hide, fit to new content, reconfigure. Slint calls the adapter (`set_visible`, `update_window_properties`) from inside the platform's own dispatch, when the Wayland state is borrowed, so the adapter only queues.
3. Render the windows that asked for it and have no frame callback pending.
4. `event_loop.dispatch(timeout)`: Wayland events (through `WaylandSource`, which flushes before sleeping) and the event-loop proxy's channel.

The timeout is zero while a window has a render pending and is not waiting for a frame callback, a key's repeat deadline while one is held, otherwise `slint::platform::duration_until_next_timer_update()` (`None` sleeps until an event). The proxy is a calloop channel: `invoke_from_event_loop` closures run during dispatch and `quit_event_loop` ends the loop after the iteration. Nothing runs at rest.

`crates/runtime/wayland/examples/layers.rs` shows a bar and a content-sized panel, and `toplevel.rs` a floating dialog and a tiled window, in a headless session; their doc comments say how to run them.

**When the clock moves** (`clock.rs`). Slint keeps every animated property it evaluated since its clock last moved dependent on the clock, an animation that ends in that evaluation included (one that finished earlier is not: a patch in `vendor/patches/i-slint-core`), so each move draws their windows once more. The loop moves the clock at most once per wake-up, and only where something may need the new time: before the first event that reaches Slint (input, configures and scales, a closed surface or popup, a message from another thread), while an animation runs, when a timer is due, and before a frame. Wake-ups for frame callbacks or for events of other queues (Mesa's buffer releases) leave it. An animation starts at the clock's time when its property is evaluated after the change, so a window that is not drawn does not play a fade-in out before its first frame.

## Rendering

- `WindowAdapter::request_redraw` only sets a flag. Never render inside it and never read Slint properties there: that creates a dependency loop.
- Before rendering, request a frame callback on the surface; the swap commits it with the frame. Until the callback arrives, do not render that window again.
- **Animations** move Slint's clock, which dirties the animating properties and calls `request_redraw`; the next frame callback draws the next step. The platform adds no frames of its own. An animation a window evaluated while rendering counts for that window only (`Window::has_active_animations()`), so the loop asks both that and the global flag (`State::animating`). No frame callbacks (hidden surface, screen off) means no rendering and no animation work.
- **Every frame asks for a callback**, the last before a pause included, whose wake-up then finds nothing to draw. Asking only while a further frame is wanted needs a throttle of its own and saves a few of about 60 wake-ups a minute at rest.
- `eglSwapInterval(0)`: pacing comes from the frame callbacks; a blocking swap would stall the loop. A render that swaps nothing (FemtoVG at size 0) commits no callback, so the window does not wait for one.
- **Software renderer** (the default, and the fallback of `--renderer gpu` below): the same pacing, with Slint's `SoftwareRenderer` drawing into one of two `wl_shm` buffers per window (`shm.rs`) and damage from the rectangles Slint reports. `RepaintBufferType::SwappedBuffers` assumes the two buffers alternate strictly, so a window whose next buffer the compositor has not released does not render; the release event wakes the loop. Buffers have the size of the EGL window, are made at a window's first frame and go with its surface or a new size. No EGL context is created and no GL driver loads.
- **Frame statistics** (`frames.rs`) are plain integers updated where a frame is drawn and read only on request: frames, the total and the longest render call, frames in the last minute.

## EGL

Only with `--renderer gpu`; without it no EGL context is created.

- **Display:** `eglGetPlatformDisplay(EGL_PLATFORM_WAYLAND_KHR, wl_display)`; the `wl_display` pointer needs wayland-client's `system` backend.
- **Config:** RGBA 8 bits each (shadows are translucent), stencil 8, OpenGL ES 3.
- **Context:** made once and current without a surface (`EGL_KHR_surfaceless_context`) before the renderer is built, because FemtoVG loads its GL functions in its constructor. Every window's renderer makes its own surface current before drawing, so all windows render through the one context, and its shaders and glyph atlases stay warm when a window is hidden and shown again. The windows share one set of linked GL programs.
- **Per surface:** a `WlEglSurface` and an EGL window surface. Teardown order: make the context current without a surface, destroy the EGL surface, drop the `WlEglSurface`, then destroy the Wayland surface.
- **No usable EGL:** where EGL cannot provide an OpenGL ES 3 context with 8-bit RGBA and a stencil buffer, every window draws in software and the platform logs it, so a driver without GL ES 3, or a packaging fault, still gets a shell.
- **A lost context** (a GPU reset, or a driver that dropped its video memory over a suspend). The context asks for reset notification (`EGL_EXT_create_context_robustness`) where the display has it. A failed render or swap is the trigger: `Shared::recover_context` then asks whether the context is lost (`eglMakeCurrent` answering `EGL_CONTEXT_LOST`, `glGetGraphicsResetStatus` not `GL_NO_ERROR`, or a reset a swap saw). A real reset fails no swap: Mesa reports it once to the context, which then turns every GL call into a no-op while swaps go on succeeding, so the swap of a robust context asks for the reset status. Recovery makes a new context in a new share group, has every window rebuild its renderer on it and draw again, and logs once per loss. On the fourth loss in a row, each within 10 s of the one before, or when no new context can be made, every window draws in software from then on.
- **GPU memory** (`gpu_memory.rs`) is read from the kernel's usage stats for each open DRM file in `/proc/self/fdinfo`, on request; it does not know which window holds what.

## Scaling

- **With `wp_fractional_scale_v1` and `wp_viewporter`:** the buffer size is `round(logical × scale)`, the viewport destination is the logical size, and the buffer scale stays 1. `preferred_scale` is in 120ths.
- **Without them:** the integer buffer scale of the outputs the surface is on.
- **First frame:** start with the output's integer scale, so the first frame is not blurry before `preferred_scale` arrives. A toplevel has no output until it maps, so it starts with the largest scale of the outputs and corrects when the compositor says; the largest is never blurry and costs a second render only when the window lands on a smaller output.
- **Untrusted scales:** a scale outside 0.5 to 8 (0, or a value no display means) is logged and ignored; the surface keeps its last scale, or 1.
- **Order:** set the adapter's physical size, dispatch `WindowEvent::ScaleFactorChanged`, then `WindowEvent::Resized` with the logical size.
- **The platform sizes the EGL window** to the same rounded size the adapter reports, which FemtoVG's canvas takes. The renderer's own `resize`, which Slint calls with a truncated `logical × scale`, is ignored: at scale 1.5 a 301×201 surface would get a 451×301 buffer under a 452×302 canvas and lose the top row and right column of every frame.

## Sizing content-sized surfaces

A layer surface asks for a size; for content-sized surfaces (a switcher, an OSD, a panel) it comes from the Slint layout.

- The size comes from `WindowAdapter::update_window_properties`, which runs before `set_visible(true)` and again whenever a property it read changes; `properties.layout_constraints().preferred` is the content's size, with repeater rows counted from the first call.
- The surface asks for the preferred size on every axis it does not stretch along, and 0 (the compositor decides) on axes anchored to both edges.
- When the content changes while shown, ask for the new size (`set_size`, commit without a buffer) and draw on the configure that answers it, at that size: a frame at the old size would be drawn again at the new one. A compositor that sends none within 200 ms (`CONFIGURE_WAIT`) leaves the window drawing at the size it has, with a line at debug. A timer Slint schedules for right now, such as the one that reads the new preferred size, runs before the frame, so the first draw after a change already knows of the resize. `NormalWindow` and popups don't wait.

## Surfaces

- **Layer surfaces** are created on the output they belong to, found by name. A hidden window's surface is destroyed (Wayland and EGL); the Slint component stays, so its state survives.
- **A hidden window releases its GPU state** (`LayerWindow::release_gl`): FemtoVG's `clear_graphics_context` drops the textures, the layers of rounded clips and opacity, the shadows, the glyph atlas and the canvas, with the context current without a surface so the deletions reach the driver. `restore_gl` builds it again when the window is shown, before the first configure. A window shown once would otherwise keep all it drew. Reopening costs nothing measurable, except a lock with a big picture, which uploads it again ([ADR 0038](../decisions/0038-hidden-window-releases-gpu.md)).
- **Placement while shown:** `Handle::set_layer` on a shown window changes its layer surface in place (`set_layer`, `set_anchor`, `set_margin`, `set_exclusive_zone`, `set_keyboard_interactivity`, `set_size`, then a commit) and the next configure applies the size. Only a new namespace or output, which a layer surface cannot change, replaces the surface, and so does a new layer where the layer shell is older than version 2. The same config again changes nothing, so the framework can place a window on every pass. `LayerConfig` carries margins in logical pixels and an exclusive zone that is `Respect`, `Ignore`, `Auto` or `Reserve(n)`.
- **Reveal strip:** `Handle::reveal_strip` makes a transparent layer surface along the edge of a hidden window (`LayerWindow.reveal-edge`). It has the window's layer, anchors and output, sits on the output's edge, where a pointer pushed against it stops (the window's margin from that edge is left out, its margins along the edge are kept), is `thickness` deep and as long as the window along the edge, and takes pointer and touch, never the keyboard. Its buffer is one transparent `wl_shm` buffer of its configured size, made when the compositor configures it. `wl_pointer.enter` or a touch down calls `on_reveal`, which the runtime turns into a show of the window; the guard it returns removes the surface when dropped. It costs no frames and no timers.
- **Input region:** `Handle::set_input_region` names the rectangles of a window that take pointer input, in logical pixels from its top-left corner; clicks elsewhere go to what is below. `None` is the whole surface, an empty list none of it. It is set with a `wl_region` when the surface is created and whenever it changes, so it survives hiding and a new surface. A new region under a pointer that does not move sends no `leave`, `enter` or `motion`.
- **Blur:** `Handle::set_blur_regions` names the rounded rectangles of a surface whose background the compositor blurs, four corner radii each; `BlurRegion::strips` turns each into rectangles that follow the corner arcs (the protocol has no rounded shapes). The effect object is made with the first non-empty list. `Handle::before_frame` runs a hook ahead of the requests and render of every frame a window or one of its popups draws, so a region set there is committed with that frame; the runtime walks the window's `BlurArea` elements in it, and installs no hook for a window without one. `Handle::on_blur_active` tells whether the manager's `capabilities` has the blur bit. Without the global both do nothing.
- **Idle inhibition:** `Handle::set_idle_inhibit` keeps the session from going idle while a window is shown, with a `zwp_idle_inhibitor_v1` made with each new surface.
- **Activation tokens:** `Handle::request_activation_token(window, done)` asks `xdg_activation_v1` for a token and `done` gets it from the event loop (`None` without the protocol, or when the compositor does not answer within 200 ms, which `State::expire_tokens` enforces and the loop's timeout follows). A request with a serial must name one the seat gave this client, so the platform passes the serial of the last key press, button press or touch down while it is recent enough for the compositor to still hold it.
- **Powered-off outputs:** with `zwlr_output_power_manager_v1` the platform asks for one `zwlr_output_power_v1` per output on its own connection and follows its `mode` events, which the compositor sends only on a change. `Handle::powered_off_outputs` is the sorted set of names, `on_powered_off_changed` the callback, and the framework hands the set to `Surfaces::set_powered_off`. The mode is only read, never set. The compositor allows one such object per output, whichever client asks, so while the shell holds one, a tool such as `wlopm` cannot take that output's power; an output another client already holds counts as on.
- **Output hotplug:** the platform reports named outputs (`Handle::outputs`) and calls one callback after every change (`on_outputs_changed`, first when the loop starts with an output), where the framework makes and drops windows per output. When an output goes, the compositor sends `closed` to the layer surfaces on it; the platform destroys them and hides their windows.
- **The output a window is on:** every surface keeps the outputs the compositor says it is on, and `Handle::on_output(window, hook)` calls the hook with the last entered one when a surface enters, when a leave makes an earlier output the last entered, and when that output's own data changes. A surface that leaves its only output tells nothing, so the window keeps the last output until the next enter.
- **Exclusive zones:** a zone takes effect when the compositor processes the commit that carries it, and sway sends no event for the workspace rectangles it changes. After a commit that changed a zone the platform sends a `wl_display.sync` and calls `on_exclusive_zones_applied` when the answer comes, so the sway service reads its state again.
- **Frame hooks:** `on_first_frame`, `after_next_frame` and `after_presented` run a closure once a window has committed a frame, with either renderer, at no cost for a window nobody waits on; a frame of a popup also runs the `after_next_frame` hooks of the windows it opens from.

### Presentation feedback

`Handle::after_presented(window, hook)` runs `hook` once a frame the window draws from now on is **presented on an output**: `wp_presentation` feedback for each frame drawn while someone waits, and where none comes (the compositor lacks the protocol, or the frame has no damage, so nothing is presented) the frame's callback, which compositors send a surface they show and hold back from one they do not. The window is asked for such a frame, so one whose content does not change draws it anyway. The hook gets `Presentation::Presented`, or `Discarded` when the window's surface goes first (hidden, closed with its output, replaced): a caller still waiting asks again. A frame the compositor discards because a later one took its place leaves the wait to the later one. Nothing else ends the wait, no timer either: with no output, or the window's outputs powered off, nothing is presented, and under another client's session lock the hook waits for the lock to end.

## Toplevels

`Handle::set_toplevel(window, ToplevelConfig { app_id, floating, decorations })` makes a window an `xdg_toplevel`, a window of the compositor's; `set_layer` makes it a layer surface again, and a shown window changes role by getting a new surface. The compositor places, sizes and focuses it. `toplevel.rs` maps Slint's properties to what the protocol takes and `state.rs` holds the role beside layer, popup and lock; rendering, frame callbacks, scale, input, popups and the idle inhibitor are the ones of every surface (found by `wl_surface`, not by role).

- **Globals:** sctk's `XdgShell` binds `xdg_wm_base` and `zxdg_decoration_manager_v1`. It also binds `xdg_wm_dialog_v1` when offered and leaves it: sway has none, and Hyprland uses it only to dim a parent, which a shell's dialog lacks.
- **Creating one**, before the first buffer, in one commit: the decoration request, the app id, the title and the size hints, then a commit without a buffer. A buffer before the first configure is a protocol error, so the first configure creates the EGL surface.
- **Title and size hints are Slint's:** `update_window_properties` hands the adapter the window's title and the layout's minimum, maximum and preferred size. With `floating`, both bounds are the preferred size (at least 1×1), which makes sway and Hyprland float and centre the window; both read the hints at map, so they go out in the first commit, and a floating window cannot be resized afterwards. A maximum below the minimum on a limited axis is raised to it (a protocol error otherwise). The title and the app id are cut at 1024 bytes.
- **Configure:** sctk acks inside its dispatch before the handler runs. A size the compositor names is obeyed exactly on each axis; an axis it leaves 0 takes the content's preferred size, and so does the first configure, which has no size on sway.
- **Close:** `xdg_toplevel.close` is `WindowEvent::CloseRequested`: Slint's close handler runs, and the default hides the window. When the window is not visible afterwards, the platform raises the same notification as a closed layer surface, so the framework counts the window as hidden.
- **Popups:** `show_popup` takes the toplevel's `xdg_surface` as the popup's parent. A toplevel that maps closes the grabbing popups first, as an exclusive layer surface does.
- **During a session lock** a toplevel that maps is in the compositor's tree and renders, but the lock covers it and the keyboard stays on the lock surface; when the lock ends it gets the keyboard at once.

## Session lock

`Handle::lock_session` asks for `ext_session_lock_manager_v1.lock`, and the shown lock windows (`set_lock_output(window, output)` makes a window the lock window of an output) get the output's lock surface instead of a layer surface ([ADR 0029](../decisions/0029-lock-unlocks-only-by-pam.md) has the security model).

- `LockState` is `Unlocked`, `Locking` (asked), `Locked` (the compositor sent `locked`) or `Refused` (`finished` without `locked`); `watch_lock` callbacks hear changes and the first call reports the current state.
- **A lock is refused** only when the compositor lacks the protocol, or when no window is a lock window and the config has no kind of lock window (`set_lock_window_kind`: nothing could ever unlock it). **With no output** the lock is still made: the compositor blanks every output that appears until a lock surface covers it, which a lock window gets when its output comes back.
- Lock surfaces are made right after `lock`, not after `locked`: the compositor may wait for them to avoid blank frames. A window whose output is not known yet waits for it; a new output gets its surface when its window is shown; at most one per output.
- The compositor sizes the surface (`configure` is exact); nothing is committed before the first configure is acked. It then renders as any window. There is no input region, idle inhibition or layer config, and popups are drawn inside the window: a lock surface cannot have an `xdg_popup`.
- `unlock_session` before `locked` waits for it. After `unlock_and_destroy` the lock surfaces are destroyed. A lock object dropped while locked (process exit) is the protocol's `invalid_destroy` and leaves the session locked on purpose.
- **Keyboard while locked:** only lock surfaces take it. sway gives a layer surface of the locking client the keyboard when it maps with interactivity, so from `lock` until the lock ends every layer surface is placed with keyboard interactivity `none` and committed before the lock surfaces are made, and gets its own setting back at the end. Keys for a window that is not a lock window are dropped while locking or locked.
- **Several outputs:** sway gives the keyboard to one lock surface and a click on another does not move it. Slint starts a window active, so a focused field in every other lock window would show its cursor while its keys go elsewhere: `show` tells a lock window that does not have the keyboard `WindowActiveChanged(false)` before it maps. The vendored i-slint-core takes the focus back at once from a `focus()` that runs in a window it was told is inactive.
- **Popups and grabs:** `start_lock` removes every popup surface before it asks for the lock, and `show_popup` closes a popup at once while the state is `Locking` or `Locked`, so none takes a grab. A layer surface with exclusive keyboard interactivity closes the grabbing popups before it maps.
- **The lock's edges:** `start_lock` ends the fingers down in windows that are not lock windows, since their touches are barred from then on. `end_lock` tells `Focus` for each lock window it removes, so none stays active or keeps `Surface.keyboard-focused`.
- **An enter before the keymap:** a compositor sends a client's `get_keyboard` the keymap only while the seat has an active keyboard, so after the keyboard in use is unplugged a new keyboard gets `enter` and no `keymap`, and sctk drops such an `enter`. `first_keymap.rs` sends sctk a default keymap first, so the `enter` takes effect at once; a shell that restarts into the lock then shows `Surface.keyboard-focused`.
- **Pointer while locked:** sway keeps the pointer on the locking client until the first lock surface maps, so for a window that is not a lock window the platform drops presses, releases and axes and turns an enter or a motion into a pointer exit; a leave passes. The drop is logged at `debug` without the position.
- **A lost keyboard:** sway gives the keyboard to another client's layer surface that maps during the lock, and to an Xwayland window that asks for it. A `leave` on a lock surface while `Locked` that no `enter` follows is a lost keyboard: the platform retakes it by making the lock surface again, at most three times per lock, logs it at `warn` and publishes `LockScreen::keyboard_elsewhere`.
- **The lock on screen:** the compositor says `locked` before a lock frame is presented. `LockScreen::presented` turns true once every shown lock window has a lock surface that committed a frame, and false when the lock ends; the lock service holds the sleep inhibitor until then, at most 2 s. `watch_lock_activity` reports a key, pointer or touch event at a lock window, at most twice a second.

## Popups

Slint's `PopupWindow`, and the `ComboBox` built on it, is an `xdg_popup` of the surface it opens from, so a 30 px bar can open a 400 px panel.

- **The hook:** before showing a popup, Slint asks the window adapter for a child adapter (`WindowAdapterInternal::create_child_window_adapter`), then calls the new adapter's `set_position` (relative to the window of the element that opens the popup), `set_size` (from the popup's layout) and `set_visible(true)`. `set_size` dispatches `Resized` right away: Slint lays the popup out before its surface exists. Without `xdg_wm_base` or on a lock surface the hook returns `None` and Slint draws the popup inside its window.
- **Parent and placement:** the `xdg_popup`'s parent is the window of the element that opens it (`zwlr_layer_surface_v1.get_popup` for a layer surface, or the popup it opens from). The `xdg_positioner` anchors to that element with the anchor, gravity and offset that put the popup where Slint asks while nothing constrains it; sliding on both axes keeps it on the output, and flipping too on an axis where the popup sits at most a small gap (16 px) from its opener.
- **Renderer and scale:** each popup has its own FemtoVG renderer on the shared EGL context, told its window when it is made, since Slint measures the popup's text before it introduces renderer and window. A popup starts at its parent's scale until its own `preferred_scale` arrives.
- **Grabs:** a popup that closes on clicks takes an explicit grab with the serial of the last button, key or touch down, so the compositor dismisses it on a click outside the shell's surfaces (`popup_done`); the platform destroys it and closes it on Slint's side. `no-auto-close` popups and tooltips take no grab, and tooltips no input. Only a grabbing popup's popups may grab.
- **Destroying:** only the topmost popup may go, so hiding a surface destroys its popups first, newest first.
- **Keyboard:** sway keeps the keyboard on the layer surface while its popups are open, so keys go to the popup opened last, where Slint moved the focus. A layer surface is exclusive while a popup that grabs is open over it, whatever its `keyboard-focus` says, and its interactivity is committed before the grab. The platform closes a popup on Escape when nothing in it has the focus, or when a text field has it with no `FocusScope` around the field.
- **Input hook:** `Handle::set_input_hook(window, hook)` gives a window and its popups a hook that `dispatch_key` calls with every key press and release, and the pointer path with every motion (not an enter), before Slint; it returns whether it took the event. It is how key navigation sees arrows before the config's elements. A window without a hook pays one `Option` check.
- **Not native:** `ContextMenuArea` and `MenuBar` menus with their submenus stay inside their window; Slint shows them without asking for a child adapter. A `PopupWindow` declared in another popup's content opens natively, but its own `close()` misses it (slint-interpreter shows it through the root window and closes it through the popup's); a click outside closes it.

## Input

- **Pointer:** sctk delivers surface-local logical coordinates; they are forwarded as `PointerMoved`, `PointerPressed`, `PointerReleased`, `PointerExited` and `PointerScrolled` (Linux button codes; `BTN_LEFT` is 0x110). Scroll deltas are negated: Wayland's axis grows downwards, Slint's upwards.
- **Keyboard:** Slint tracks modifier state from `KeyPressed` and `KeyReleased` for `Shift`, `Control`, `Alt` and `Meta`, so modifier keys are forwarded too. Keys go to the window that has the keyboard focus (`enter`); special keys as Slint's `Key`, others as their text. Where xkb types a control character (Ctrl+A types `\u{1}`), the key's own character goes instead, so shortcuts see the letter with Control held.
- **Key repeat** (`repeat.rs`). wlroots compositors (sway) send the seat's rate and delay (`wl_keyboard.repeat_info`) and leave repeating a held key to the client; a compositor that repeats keys itself sends `repeated` key events, which take the same path. The timer is a deadline in the event loop's timeout, so no key held means no wake-ups. Which keys repeat is the keymap's to say; sctk keeps its compiled keymap to itself, so its text is compiled again, on a thread of its own, since a compile takes milliseconds the dispatch must not wait. A repeat is marked `repeat` on the key event, and key navigation ignores repeats for activation.
- **Modifiers on enter:** `wl_keyboard.modifiers` follows `enter`, so a switcher whose Alt was released before its surface mapped sees `alt = false` right away. A modifier already held when the focus arrives has no key event: its press is synthesized from the modifiers event, and everything held is released on `leave`, so Slint's state matches the compositor's. The release, and the deactivation that makes Slint forget its modifiers, wait until the dispatch ends (`keys::Focus`): sway leaves an exclusive layer surface and enters it again in one batch when window focus changes behind it, and a leave-enter pair tells nothing.
- **`Surface.keyboard-focused`:** `Handle::on_keyboard(window, hook)` calls `hook(true)` when the window's surface gets `wl_keyboard.enter` and `hook(false)` when the keyboard left it for good (another surface took it, the seat lost its keyboard, or a hide). `hook(true)` waits for the modifiers that follow the `enter` and publishes them first.
- **Escape:** `Handle::on_unhandled_escape(window, hook)` calls `hook` when an Escape press reaches the window and no key handler accepted it and no text field took it; the runtime turns it into `escape-hides`.
- **Pointer over a window:** `Handle::on_pointer_over(window, hook)` feeds `Surface.pointer-over`, worked out once per `wl_pointer.frame` from the surface the pointer is in: the root of its window, following a popup's owner through nested popups, unless that window is barred while the session is locked. A move from a bar into its popup changes nothing.
- **Cursor:** on `enter` and whenever the `mouse-cursor` under the pointer changes, the window sets its shape with `wp_cursor_shape_v1`. Slint reports changes only through its internal hook `WindowAdapterInternal::set_mouse_cursor`, which is why the crate depends on `i-slint-core`, pinned to Slint's version.
- **Sent keys:** `Handle::send_key(fallback, text, modifiers)` and `send_key_except(except, text)` queue a key that the event loop presses and releases in the window `keyboard_target` names, so a popup over it gets it. `except` windows are skipped when they have the keyboard: the runtime passes those that declare `pad-key-pressed`.
- **Touch** (`touch.rs`). With `wl_touch` bound, each `down`, `motion`, `up` and `cancel` becomes `WindowEvent::internal(InternalEvent::Touch { id, position, phase })`, which Slint's own touch path takes: the first finger is a pointer, a second one ends the first's press and starts a pinch. A finger stays with the window its `down` landed in until it lifts; its id is the lowest one no finger down uses. A `cancel`, the capability going and a window losing its surface end the fingers concerned with `TouchPhase::Cancelled`. Without `wl_touch`, sway simulates a pointer from the first finger. While the session is locked, a touch in a window that is not a lock window is dropped. A touch down records its serial, so a popup opened by a tap takes its grab. The headless compositor has no virtual touch device, so touch is covered by unit tests only.
- **The keyboard on tap:** sway gives a layer surface the keyboard on a click but not on a touch, so a window with `on-click` focus whose text field is tapped would get no keys. The platform places such a window exclusive while a text field of it has the focus after a tap (Slint's `text-input-focused`, learned from `input_method_request`), and back to on-demand once the field loses it.
- **Touch typing** (`touch_typing.rs`) is a pure state machine behind `Keyboard.touch-typing`: it turns on when a finger lifts on a window whose focused element is a text field, and off when the field loses the focus, the window loses the keyboard or goes, a key arrives from the seat's keyboard, or a pointer button is pressed. `Keyboard.input-type` carries the field's input type, and `Keyboard.dismiss()` ends it until the next such touch.
- **Seat capabilities:** a seat may have no keyboard, pointer or touch. Get them when the capability appears, release them when it goes.

## Clipboard

Paste and copy in the shell's own text fields (`clipboard.rs`). Slint's `TextInput` calls `Platform::clipboard_text` and `set_clipboard_text` synchronously from inside a key event, where the state is borrowed by the dispatch, so the data device lives in `Shared`, not in `State`.

- **Paste:** the selection offer and its MIME types are all the platform keeps. On Ctrl+V it picks `text/plain;charset=utf-8`, `UTF8_STRING` or `text/plain`, sends `receive` with a pipe, flushes and reads until EOF with `poll`, for at most 200 ms and 1 MiB in total. That blocks the UI thread for up to 200 ms, the one deliberate exception to "never block". `x-kde-passwordManagerHint` is ignored: the user asked for this paste.
- **Copy:** a `wl_data_source` offering the three types, set with the serial of the seat's last key, button or touch down. `send` writes as the reader's pipe drains, on the loop (`transfer.rs`), so a copy of more than the pipe holds arrives whole. Our own copy answers a paste from memory: the blocked loop could not serve its own `send`.
- **Locked:** both calls do nothing while the platform holds the session lock.
- **Not supported:** the primary selection, Shift+Insert and Ctrl+Shift+V (Slint maps Ctrl+V, Ctrl+C and Ctrl+X only).
- **Other programs:** this clipboard is for the shell's own fields. Reading and writing the selection for other programs is the `protocols` service's `Clipboard`, on a connection of its own.

## Drag and drop

A drag from another program into a window, and a drag out of one (`state/data.rs`, [ADR 0042](../decisions/0042-drops-into-windows.md)). The pure parts are `state/incoming.rs` (the machine of one drag: reading, hovering, rejected; the generation that drops a stale read; what the compositor is told, once per change; when `finish` may go) and `state/drop_payload.rs` (which offered types are read, the text, the list of files). `transfer.rs` has the incremental `Reader` and `Writer` and `Transfers`, which registers a pipe with the event loop (a source per pipe, a deadline in the loop's timeout, nothing at rest). Each of these has `proptest` properties over random event sequences and hostile bytes next to its unit tests.

- **`enter`:** the offer comes from the data device (`Clipboard::drag_offer`). A window the surface belongs to, a type the window takes and no session lock start the reads; otherwise the offer is refused with `accept(None)` and `set_actions(none)`. `motion` keeps the last position until the reads are done, then each one is a `process_drag_event(Move)` on the window, with `AllowedDragActions` from the source's actions (copy only if it gives none, never `ask` or link) and the proposed action without modifiers.
- **`leave`, a window that goes (`State::remove`), a lock that starts, a new `enter`:** the reads are cancelled and Slint gets `Leave` if it got a move.
- **`drop`:** `process_drag_event(Drop)`, then `finish` only if the window returned copy or move and the compositor chose copy or move (`may_finish`), then `destroy`. A `finish` after `none` or `ask`, or before an accepted type, is a fatal protocol error.
- **Bounds:** a text of at most 1 MiB and a list of at most 64 KiB, each within a second, one read per type and enter, the reads of an older enter cancelled. A source can't make the loop wait: a read takes at most 64 KiB a call.
- **Logs:** `debug` lines for `drag entered`, `drop read started`, `done`, `gave up` and `cancelled` (every start ends in one of the three), `drag left` and `drag dropped`.

A drag out of a window starts in `LayerWindow::start_drag` and is carried out in `state/drag_out.rs`:

- **The origin.** `drag.rs` notes, as the pointer and the touch report them, the press a drag could start from: the first button down, the serial of its press, its surface and window, with how many buttons are down (the compositor takes only the grab's own serial with exactly one down), or a finger's down. `start_drag` reads it, the data (`state/drag_source.rs`: the text and the absolute paths the data has, as the types offered), the session lock and whether a drag is under way (`Shared::dragging`), and returns `false`, which makes Slint drag inside the window, unless all hold; otherwise it queues `Request::StartDrag`, which the loop carries out before the next event.
- **The start.** `Clipboard::start_drag` makes the source with its actions (`create_drag_and_drop_source`) and starts the drag with the press's serial; `drag_icon.rs` makes the icon (one `wl_shm` buffer, at most 256×256, none for a larger or empty `drag-image`) first. A payload is written when a target asks (`send_request`), through the copy's writers.
- **The machine** (`state/outgoing.rs`, pure): `Requested` until the pointer leaves the origin surface (or a drag enters one of ours) shows the compositor took the start; `dnd_drop_performed` starts the 10 s the target has to finish; `dnd_finished` reports the last action chosen, any `cancelled` reports `none`, except a `cancelled` before the start was taken with the button still down, which goes on in the window (`start_in_window_drag`). One deadline, in the loop's timeout, covers the 10 s and a five-minute watchdog.
- **Whatever ends it** drops the source and the icon, clears `Shared::dragging`, and sets `drag_ended`, which wakes the framework (`Handle::on_drag_ended`) to hide the windows that waited. A lock that starts, a lost pointer or touch, a window that is gone and `Handle::cancel_drag` (a reload) end it as a cancel.
- **Logs:** `debug` lines for `drag source created`, `drag taken by the compositor`, `drag action chosen`, `drag dropped on a target`, `drag ended`, `drag not started` and `a drag stays in the window` with the reason.

What the compositor does (sway 1.12, wlroots 0.20; read in the source and checked in a headless session):

| Fact | Consequence |
|---|---|
| A layer surface with keyboard interactivity `none` gets `wl_data_device.enter` (and `motion`, `leave`, `drop`), as one that takes the keyboard does | Every window takes drops, whatever its keyboard setting |
| While an `xdg_popup` grab is open, the pointer reaches no other client: another client's drag can't start, and its button press is the end of the grab | A drag from another program never arrives while a popup grab is open |
| A pointer drag start sends the source's own window `wl_pointer.leave`; no key events reach any client during a drag, and after it sway gives the keyboard back to its focus | A window can't see modifiers during a drag; a drag source's window may get the keyboard back |
| The offer carries its types before `enter`; `drop` is sent only if the offer was accepted with an action chosen, otherwise the release destroys the source (`cancelled`) | A refused drag ends as a `cancelled` source |
| After `finish`, wlroots destroys the offer and the source gets `dnd_finished` and then `cancelled` | A source that waits for `dnd_finished` also sees `cancelled`; the source is gone by then, and the second event is ignored |
| `finish` with action `none` or `ask`, or before `accept`, is a protocol error for the connection | `may_finish` |
| An offer destroyed without `finish` cancels the source, as does a target that dies after the drop; a target that keeps an offer and never finishes holds the source for ever, as the compositor has no bound | The offer is always destroyed; the 10 s after the drop |
| A drag that ends while the session is locked leaves the lock surfaces without the keyboard (the typed password reaches no lock window), whether or not this platform takes drags | A new lock client takes the lock over; not an effect of drops |
| A drag start is accepted only for the serial of the press that began the grab, with exactly one button down and the origin the pointer's surface; otherwise the source gets `cancelled` and nothing else | `drag.rs` keeps the first press's serial, and a start with another button down stays in the window |
| A drag that starts takes the pointer from the window: it gets `wl_pointer.leave`, and no pointer event, not the release, until the drag ends | The leave is the sign the compositor took the start |
| A touch drag start sends `data_device.enter` for the origin surface instead | Any `enter` confirms a start |

## Slint platform requirements

- `WindowAdapter` needs `window()`, `size()` (physical pixels) and `renderer()`. Create it with `Rc::new_cyclic` so `slint::Window::new` gets the weak self.
- `Platform::new_event_loop_proxy` is effectively required: without it `slint::invoke_from_event_loop` fails and `spawn_local` does not work. The proxy is the calloop channel.
- `duration_since_start` drives animations; the default (process start) is fine.
- `set_platform` can be called once per process. Slint's testing backend installs its own platform, so UI-logic tests run in separate test binaries.

## sctk specifics

- `delegate_dispatch2!(App)` is a blanket `Dispatch` implementation over `Dispatch2` user data. Protocols sctk does not wrap (fractional scale, viewporter) need a local user-data type that implements `Dispatch2`; `()` conflicts with the blanket implementation.
- Frame callbacks: `surface.frame(&qh, FrameCallbackData(surface.clone()))` reaches `CompositorHandler::frame`.
- **Never call `DragSource::set_actions`.** In sctk 0.21.1 it sends `wl_data_source.set_actions` twice on a version 3 source (`data_source.rs`), and wlroots ends the connection of a client that sends it twice. `create_drag_and_drop_source` sets the actions once, where the source is made. A change that removes the duplicate call upstream would make it safe.
- Keyboards: `get_keyboard` without a loop handle gives no key repeat; `get_keyboard_with_repeat` is used where repeat matters, wrapped by `first_keymap.rs`.

## Packaging

- Slint's font discovery (fontique) links fontconfig, so a build needs fontconfig visible to pkg-config and the library installed at run time.
- `khronos-egl` with the `static` feature links libEGL from libglvnd directly.
- The crate is the only one with `unsafe` (`#![expect(unsafe_code)]` at its root, for EGL's raw pointers and the shm canvas); every block has a `// SAFETY:` comment and does one unsafe operation.

## Test events

A fact a test waits on is a `tracing` event with the target `atria_test` ([testing](../testing.md#test-mode)).
