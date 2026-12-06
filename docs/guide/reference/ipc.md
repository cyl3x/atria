# IPC protocol

The running shell listens on a Unix socket; `atria msg` is one client, and a script or another program can be another. The types are `Request`, `Response` and the types they hold in `atria_ipc` (`atria_ipc::send` and `atria_ipc::send_waiting` are the client's side). A test keeps this page in step with them: every `→` and `←` line below parses as a request or a response.

## Transport

- **Socket:** `$XDG_RUNTIME_DIR/atria/<WAYLAND_DISPLAY>/ipc.sock`, one shell per Wayland display. An unset display is `wayland-0`; bytes other than letters, digits, `-` and `_` in the display name are percent-encoded.
- **Framing:** JSON lines. The client writes one request object per line and reads one response object per request, in order, on a connection it keeps as long as it likes.
- **Every line gets an answer:** a line that is not a request, or is longer than 64 KiB, gets an `error` response, and the connection stays open.
- **Compatibility:** unknown fields are ignored, and a field a response leaves out has its default, so the wire format grows by adding fields, requests and enum values. A client ignores a value of an enum it doesn't know (a `code`, an `instances`, a window `role`), or treats it as "other": the Rust types do (`ErrorCode::Unknown`). What is not additive raises the protocol number, which `version` answers (`1`).

## Requests

The variant is the `command` field; its fields sit next to it.

| `command` | Fields | Does |
|---|---|---|
| `reload` | none | Reloads the config and `settings.toml`. |
| `quit` | none | Quits the shell. |
| `version` | none | Answers with the shell's package version in `value` and the protocol number in `protocol` (`msg version` prints both). |
| `show` | `namespace`, `argument` (a string, left out when empty), `output` (an output's name, left out when none) | Shows a window that starts hidden: every instance of a per-output window, or only the one on `output`. The window reads `argument` as `Surface.argument`. |
| `hide` | `namespace`, `output` (optional) | Hides a window that starts hidden, on every output or on `output` only. |
| `toggle` | `namespace`, `output` (optional) | Shows a window that starts hidden if it is hidden, hides it otherwise; without `output`, a per-output window is hidden when any instance is shown. |
| `list` | none | Lists the handlers, the windows that start hidden and the normal windows the shell has; a normal window's `title` comes with it. |
| `stats` | none | Answers with the shell's own numbers (`msg stats --json` prints them). |
| `status` | none | Answers with each service's state: since when, restarts, the last error, what it waits for, and whether it runs and the loaded config imports it (`msg status --json` prints it). |
| `why` | `global` | Answers with why the service behind the global runs or doesn't, and what its work is (`msg why --json` prints it). |
| `log` | none | Answers with the last warnings and errors the shell logged (at most 100, each cut at 1 KB), oldest first, one per line in `value`; no `value` when there are none. `atria report` prints them. |
| `call` | `name`, `args` (strings, default none), `wait` (default false) | Calls a handler, a public callback of the config's windows. Arguments are converted to the handler's parameter types: `string`, `int`, `float`, `bool`. |
| `action` | `global`, `action`, `args` (strings, default none) | Sends an internal action of the service behind the global, one no window's callback sends, such as `reconnect` for `Network`. Arguments are converted to the action's parameter types. |
| `elements` | `namespace`; the selector `id`, `label`, `role` and `output` (each optional) | Lists the accessible elements of the namespace's windows, shown or hidden, that match every selector field given: `id` is the element's `accessible-id`, `label` its accessible label, `role` its role. Only in a shell started with `ATRIA_TEST_MODE=1`; otherwise an error. |
| `tree` | `namespace` and `output` (each optional) | Answers with the element tree of the windows with the namespace, or of every window without one, on `output` only if given. A hidden window is listed without its elements. Read-only, so a shell answers it outside test mode too; an unknown namespace is an error that lists the windows. |
| `activate` | `namespace`; the selector `id`, `label`, `role` (at least one) and `output` (optional) | Runs the accessible default action of the one element the selector names, skipping Wayland input. Only in test mode; an error for an empty selector, or unless exactly one element matches. |
| `tap` | `namespace`, `x` and `y` (the window's logical pixels) | Puts a finger down and up at that point of the one window with the namespace, through the code a touch screen's events take. Only in test mode; an error unless exactly one window has the namespace. For tests: headless compositors have no touch device. |
| `test-events` | `after`: the last event number the client has seen (0 for all) | The events the shell recorded after that number, oldest first, as JSON in `value`: the latest number (`last`), how many the ring no longer holds (`lost`), each name's total (`counts`) and the events. Only in test mode; not public interface. |

A `call` with `wait` set accepts a `pending` response before the answer, for a handler that answers later (`Ipc.defer`). Closing the connection while waiting cancels the call in the shell.

## Responses

The variant is the `status` field.

| `status` | Fields | Means |
|---|---|---|
| `ok` | `value` (a handler's string result), `listing` (for `list`), `stats` (for `stats`), `elements` (for `elements`, a list), `tree` (for `tree`), `services` (for `status`, a list), `why` (for `why`), `protocol` (for `version`); each left out when absent or empty | Done. |
| `error` | `code` (one of the codes below, left out for an unknown kind); `message` (for a person to read, never to match); `hints` (short lines on what to try) left out when empty | Not done. |
| `pending` | none | The handler answers later; the final response follows on the same connection. Sent only to a `call` with `wait`. |

A `stats` answer is for people and for `msg stats --sample`, which takes the difference of two answers for a rate. It has these sections, each with defaulted fields; a client ignores fields it doesn't know:

- `process`: the memory (`memory.gpu` is what the shell holds on a GPU, `null` without one that reports it) and `thread_cpu`, the CPU time per thread name.
- `config`: what the last load cost.
- `windows`: one entry each, with `starts_hidden`, `role` (`layer`, `lock`, `normal` or `logic`, a `Logic` counting as if shown), `title` (a normal window's), `keyboard_focused`, the pointer, the `placement` asked of the compositor, and the frame clocks: `first_frame_ms`, `last_frame_ns` and `shown_frame_ns`. Each is `null` until it applies.
- `services`: the counts of a service's snapshots and `apply_us` and `apply_max_us`, the UI thread's time applying its updates.
- `tasks`: one entry per service as the logs name it, with the `globals` it fills, its polls and its blocking jobs (`polls`, `poll_us`, `jobs`, `job_wall_us`, `job_cpu_us` and their maxima), all since the shell started, in microseconds.
- `helpers`: one entry per program the config runs repeatedly, since the row started: a `Source`'s command (`kind` `source`, `name` cut to about 40 characters), a script global's program (`script`, the global's name) and the commands of `Exec.run` (`exec`, one entry). Each has `runs`, `running`, `lines` (printed by followed programs, one per run that printed) and `cpu_us`, the CPU time of the program and the processes it waited for. `Exec.shell` and `Exec.spawn` aren't counted.
- `caches`.

A `status` answer holds `services`, one entry per service by its library `global`: `running` (false when it failed to start and is tried again at the next load), `wanted` (the loaded config imports the global), `available` (`null` for a service that never says), `unavailable_reason`, `waiting_for` (words; empty while available), `since_ms_ago` (since the availability last changed, `null` if it never did), `restarts` (runs that failed), `last_error` (the last failure with its source chain, kept after recovery; empty if none) and `demand` and `demanded_by` (the costly reads, queries and placed elements that counting windows have of it, and which windows). It is the `services` of a `stats` answer without the costs, answered at once; a client ignores fields it doesn't know.

An `elements` answer lists, in tree order, the elements that have an accessible role: `namespace`, `output` (or `null`), `role` (`button`, `text`, `text-input`, `list-item`, …), `label`, `id`, `value`, `description`, `placeholder`, `enabled`, `checked` (`null` unless checkable), `x`, `y`, `width`, `height` (logical, relative to the window's surface), `opacity` and `popup` (true for an element inside a `PopupWindow`). A popup's elements are placed where the compositor put the popup (it flips and slides popups, so not where the config's `x` and `y` say): their `x` and `y` already include the popup's origin, so the point is the window's surface for every element.

A `tree` answer holds `windows`: per window `namespace`, `output` (or `null`), `shown` and, for a shown window, `root`, an element with `type`, `bases` (the types it inherits, nearest first), `id` (the Slint `id`), `layout` (`horizontal`, `vertical`, `grid` or `flexbox`, for a layout), `x`, `y`, `width`, `height` (logical, relative to the window's surface, and for a popup's elements including the popup's origin, as in `elements`), `opacity` (its own times its parents'), `visible` (false when a parent clips the element away: `visible: false` or a hidden parent; an element outside the window's bounds is still true), `role` and `label` (the accessible ones), `truncated` and `children`; `id`, `layout`, `role`, `label`, `truncated` and `children` are left out when unset or empty. Typed text, text content and accessible values are never part of it, and neither is the `label` of a text (whose label defaults to its content) or a text input. Other labels are, and can carry data such as a notification's summary or a window's title. A layout's `alignment`, `padding` and `spacing` are compiled into its children's geometry and aren't in the tree. Elements nested deeper than 48 levels are left out and the last one is marked `truncated`.

A `why` answer holds `global`, `service` (its name in the logs), `running`, `reason` (in words), `referenced_by` (the loaded window definitions that reference the global), `windows` (per counting window: `window` as `namespace` or `namespace@output`, and what it `reads`, `asks` (its queries) and `places` of the service) and `work` (the service's work items that run, each with `item` and a `state` of `running`, `starting` or `backing off`).

A `listing` holds `handlers` (`name`, `parameters` with `name` or `null` and `type`, `returns` as a type or `null`, `window`) and `windows` (`namespace`, `instances` as `single` or `per-output`, `shown`, `outputs`, and `title` for a normal window).

## Error codes

A client acts on `code`, never on the wording of `message`. A client treats a code it doesn't know, or a missing one, as an error of no particular kind.

| `code` | Means |
|---|---|
| `unknown-command` | The `command` is not one this shell knows: a shell older than the client. |
| `malformed` | The line is not a request: not JSON, longer than 64 KiB, a missing field or one of the wrong type. |
| `unknown-handler` | No handler has the name a `call` gave. |
| `bad-arguments` | A `call`'s arguments don't fit the handler, or an `activate`'s selector is empty or matches several elements. |
| `handler-failed` | The handler ran and failed, or the window that deferred a call went away. |
| `not-found` | No window with the namespace (or on the output), or no element matches. |
| `refused` | Valid, and the shell won't do it now: `quit` while the session is locked. |
| `testing-only` | The request is answered only by a shell started with `ATRIA_TEST_MODE=1`. |
| `failed` | Valid, and the shell tried and couldn't: a `reload` whose config has errors. |
| `stopping` | The shell is stopping and answers nothing more. |

## Stability

From 1.0 on, a change to what is stable is a major version.

- **Stable:** the requests `reload`, `quit`, `show` (with `argument`), `hide`, `toggle`, `list`, `status`, `call` (with `wait`), `pending` and `version`; the `ok` fields they answer with; the `error` response with its `code`s; and the CLI's exit codes 0 to 3 ([command line](cli.md)). What grows additively (a request, a field, a code) is not a break, and the protocol number stays: the optional `output` of `show`, `hide` and `toggle` is such a field.
- **Not promised:** `stats`, `why`, `log` and their JSON or lines (diagnostics, which change with the shell's internals), `action`, `tree`, and the test-only `elements`, `activate`, `tap` and `test-events`.
- **The protocol number** is `version`'s `protocol`. It goes up for a change an older client can't ignore: a field or request changing its meaning, or one removed.

## An exchange

```
→ {"command":"toggle","namespace":"switcher"}
← {"status":"ok"}
→ {"command":"show","namespace":"panel","output":"DP-1"}
← {"status":"ok"}
→ {"command":"call","name":"volume","args":["up","5"]}
← {"status":"ok","value":"42"}
→ {"command":"version"}
← {"status":"ok","value":"0.1.0","protocol":1}
→ {"command":"list"}
← {"status":"ok","listing":{"handlers":[{"name":"volume","parameters":[{"name":"step","type":"int"}],"returns":null,"window":"Bar"}],"windows":[{"namespace":"switcher","instances":"single","shown":false,"outputs":[]}]}}
→ {"command":"call","name":"pick","wait":true}
← {"status":"pending"}
← {"status":"ok","value":"Monitor: DP-1"}
→ {"command":"tree","namespace":"calculator"}
← {"status":"ok","tree":{"windows":[{"namespace":"calculator","output":null,"shown":true,"root":{"type":"LayerWindow","bases":["Window"],"id":"root","x":0.0,"y":0.0,"width":264.0,"height":96.0,"opacity":1.0,"visible":true,"children":[{"type":"VerticalLayout","bases":[],"layout":"vertical","x":0.0,"y":0.0,"width":264.0,"height":96.0,"opacity":1.0,"visible":true}]}}]}}
→ {"command":"elements","namespace":"calculator","label":"answer"}
← {"status":"ok","elements":[{"namespace":"calculator","output":null,"role":"text","label":"answer","id":"","value":"42","description":"","placeholder":"","enabled":true,"checked":null,"x":12.0,"y":48.0,"width":240.0,"height":32.0,"opacity":1.0,"popup":false}]}
→ {"command":"call","name":"volum"}
← {"status":"error","code":"unknown-handler","message":"the config has no IPC handler `volum`","hints":["did you mean `volume`?","`atria msg list` shows what the shell offers"]}
```
