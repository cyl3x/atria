# Capture

A global of the `@atria` library, declared in `capture.slint`.

Pictures of the screen from the compositor's capture protocols, on any compositor that has
`ext-image-copy-capture-v1` (outputs also through `wlr-screencopy`), from the protocols service.

Capturing is the compositor's privileged protocol, which a shell running as the user's own
service may use. Pixels stay in memory and reach a file or the clipboard only through the
actions below; nothing is captured while no counting window asks for it, and the pictures are
dropped when none does. A window that calls `save` and then hides keeps counting what it read
until the service is done, so the still is held until the file is written and a `changed`
handler on `save-attempt().status` still hears it end.

A still has a name the config picks, and every action names its still: `capture("shot", …)`,
then `save("shot", …)`. Stills of different names live side by side.

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the compositor and the compositor has a capture protocol; `availability` is `not-supported` when it hasn't. The rest is empty while it isn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `windows-supported` | `in` | `bool` | Whether windows can be captured: only compositors with `ext-image-copy-capture-v1` can. |
| `windows` | `in` | \[[`CaptureWindow`](CaptureWindow.md)\] | What a screen-share chooser lists: the windows a capture can target, most recently activated first. A window the compositor gives no `ext-foreign-toplevel-list` identifier is left out, and the list is empty while `windows-supported` is false. Rows keep their place by `id`.<br><br>Kept current only while a counting window reads it. |
| `saved-path` | `in` | `string` | The file the latest save wrote; empty until there was one. |
| `sample` | `in` | `image` | The square of pixels around the point of the latest `sample-at`, transparent where the output ends, and the screen's changes follow into it. Empty before the first `sample-at` and without `wlr-screencopy`. A magnifier:<br><br>```slint Image { source: Capture.sample; image-rendering: pixelated; width: 110px; height: 110px; } ```<br><br>At a fractional scale the output's last row and column may be out of reach: they are transparent. The cursor is not in it, unless the compositor draws it into frames (a software cursor): hide it over the overlay with `mouse-cursor: none`. A frame is taken at every change of the output while a window reads it; pixels equal to the last ones update nothing.<br><br>Kept current only while a counting window reads it. |
| `sample-color` | `in` | `color` | The colour of the centre pixel of `sample`: the pixel under the point, transparent when that pixel is off the output. Followed as `sample` is.<br><br>Kept current only while a counting window reads it. |

## Queries

| Signature | Description |
|---|---|
| `pure callback preview(target: CaptureTarget, width: length, height: length) -> image` | A picture of an output or a window, scaled down to fit a box of `width` by `height`, never enlarged.<br><br>It is taken once, when first asked for. The box is in logical pixels, so the picture has the asking window's scale times as many pixels. It is empty until the first frame arrives, and for a target that is gone or can't be captured. A larger box asked for by any other preview makes the pictures that large.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback preview-every(target: CaptureTarget, width: length, height: length, interval: duration) -> image` | As `preview`, and taken again once per `interval` while it is asked for: a chooser keeps the tile under the pointer live and the rest still. Never faster than every 100 ms; an interval of 0 takes one picture, as `preview` does. A target that is asked for with `preview` as well is live too. Across windows, the shortest interval counts.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback still(name: string) -> image` | The still `name`: the whole of its source at the source's resolution, which is the output's pixels (3840 by 2160 for a 1920 by 1080 output at scale 2). Read its size from the picture, `still(name).width` and `.height`, which every region is in.<br><br>It is empty until the still exists, and after it is discarded. A counting window that asks for it keeps it: the still is dropped when no window asks any more, unless a `capture` of it is held until `discard`.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback capture-attempt() -> CaptureAttempt` | How the latest `capture` call went: its `AttemptStatus` and, while it has `failed`, the `failure`. |
| `pure callback save-attempt() -> CaptureAttempt` | How the latest `save` call went: its `AttemptStatus` and, while it has `failed`, the `failure`. |
| `pure callback copy-attempt() -> CaptureAttempt` | How the latest `copy` call went: its `AttemptStatus` and, while it has `failed`, the `failure`. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback sample-at(output: string, x: int, y: int, size: int)` | setter | Moves the point `sample` and `sample-color` are taken at: the pixel (`x`, `y`) of the output `output`, with a square of `size` pixels around it.<br><br>The point is in the output's pixels, as every region of a still is: the pointer's logical position times `Screen.scale`, which is 0 until `output-known`. `size` is cut to 1 through 64. A newer call replaces one that waits, whichever its output. The point is kept while no window reads the sample. |
| `callback capture(name: string, target: CaptureTarget)` | command | Captures the target at its full resolution as the still `name`, replacing the earlier still of that name once the new one is in.<br><br>A still costs 4 bytes a pixel of its source, held twice while shown, until `discard(name)` or until no window asks for `still(name)` any more after one did. Freezing every output holds one still each, named by its output:<br><br>```slint Capture.capture("freeze-" + Screen.name, { kind: CaptureKind.output, id: Screen.name }); ```<br><br>Captures run one at a time, in the order of the calls; a capture of a name that waits is replaced by a newer one of the name. Its attempt (`capture-attempt`, the latest call's) is `busy` until the compositor gave the still, then `done`, or `failed`: `not-found` (the output or window isn't there), `not-supported`, `compositor`, `timed-out`, or `failed` when `discard` or a newer capture of the name dropped it first. It needs no read of `still(name)`, so it works before the window that shows the still is shown. |
| `callback save(name: string, path: string)` | command | Writes the whole still `name` to the path as a PNG that only its owner can read.<br><br>A file there is replaced, and a symlink there is replaced, not followed. Missing directories on the way are created. A leading `~/` is the home directory. This and `save-region` are the only places pixels are written to.<br><br>Its attempt (`save-attempt`, which `save-region` feeds too) is `busy` until the file is written, then `done` (`saved-path` is the file), or `failed`: `write` (the reason is in the detail) or `not-ready` (no such still, or a newer one is on its way). A failed save leaves the still where it was. |
| `callback save-region(name: string, path: string, region: CaptureRegion)` | command | As `save`, for a rectangle of the still, cut to the still; it reports on `save-attempt`. A rectangle with nothing left of it fails `write`. |
| `callback copy(name: string)` | command | Makes the whole still `name` the clipboard's selection as `image/png`.<br><br>It needs no read of `Clipboard`. The service serves the picture until another client copies something, as for `Clipboard.set-text`, even after the window and the still are gone. Its attempt (`copy-attempt`, which `copy-region` feeds too) is `busy` until the clipboard has it, then `done`, or `failed`: `write`, `not-ready`, or `failed` when a newer copy took its place. |
| `callback copy-region(name: string, region: CaptureRegion)` | command | As `copy`, for a rectangle of the still; it reports on `copy-attempt`. A rectangle with nothing left of it fails `write`. |
| `callback discard(name: string)` | command | Drops the still `name`. |

## Use

```slint
import { Capture } from "@atria/capture.slint";
```

Shown in `examples/features/capture`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 4 more.

How-to: [A screen-share chooser](../../how-to/screen-share-chooser.md), [A screenshot tool](../../how-to/screenshot.md).
