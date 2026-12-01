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

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `available` | `in` | `bool` | Whether the service reaches the compositor and the compositor has a capture protocol; `availability` is `not-supported` when it hasn't. The rest is empty while it isn't. |
| `availability` | `in` | [`ServiceAvailability`](ServiceAvailability.md) | `available`, or why the service doesn't reach its backend. |
| `windows-supported` | `in` | `bool` | Whether windows can be captured: only compositors with `ext-image-copy-capture-v1` can. |
| `has-still` | `in` | `bool` | Whether `still` holds a picture. |
| `still` | `in` | `image` | The still: the whole of its source at the source's resolution, which is the output's pixels (3840 by 2160 for a 1920 by 1080 output at scale 2). Costs 4 bytes a pixel, held twice while shown. A counting window that reads it keeps the still; it is dropped when none does and `capture` hasn't asked for it.<br><br>Kept current only while a counting window reads it. |
| `still-width` | `in` | `int` | The still's width in pixels; 0 without `has-still`. |
| `still-height` | `in` | `int` | The still's height in pixels; 0 without `has-still`. |
| `saved-path` | `in` | `string` | The file the still was last written to; empty until it was. |

## Queries

| Signature | Description |
|---|---|
| `pure callback preview(target: CaptureTarget, width: length, height: length) -> image` | A picture of an output or a window, scaled down to fit a box of `width` by `height`, never enlarged.<br><br>It is taken once, when first asked for. The box is in logical pixels, so the picture has the asking window's scale times as many pixels. It is empty until the first frame arrives, and for a target that is gone or can't be captured. A larger box asked for by any other preview makes the pictures that large.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback preview-every(target: CaptureTarget, width: length, height: length, interval: duration) -> image` | As `preview`, and taken again once per `interval` while it is asked for: a chooser keeps the tile under the pointer live and the rest still. Never faster than every 100 ms. A target that is asked for with `preview` as well is live too. Across windows, the shortest interval counts.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback capture-attempt() -> CaptureAttempt` | How the latest `capture` call went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |
| `pure callback save-attempt() -> CaptureAttempt` | How the latest `save` call went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |
| `pure callback copy-attempt() -> CaptureAttempt` | How the latest `copy` call went, as any window, key binding and `atria msg` made it: `idle` while nothing was called or after it ended and nothing watched it, `waiting` while the service is unavailable, `busy`, then `done` or `failed` with the `failure`. It holds nothing in the config, so rows made again lose nothing. A call that asks for what is already under way joins it. |

## Actions

| Signature | Kind | Description |
|---|---|---|
| `callback capture(target: CaptureTarget)` | command | Captures the target at its full resolution as the still.<br><br>Its attempt (`capture-attempt`) is `busy` until the compositor gave the still, then `done`, or `failed`: `not-found` (the output or window isn't there), `not-supported`, `compositor`, `timed-out`, or `failed` when `discard` dropped it first. It needs no read of `still`, so it works before the window that shows the still is shown: the still is then held until `discard()`, or until a window that read the still doesn't any more. |
| `callback save(path: string)` | command | Writes the whole still to the path as a PNG that only its owner can read.<br><br>A file there is replaced, and a symlink there is replaced, not followed. Missing directories on the way are created. A leading `~/` is the home directory. This and `save-region` are the only places pixels are written to.<br><br>Its attempt (`save-attempt`, which `save-region` feeds too) is `busy` until the file is written, then `done` (`saved-path` is the file), or `failed`: `write` (the reason is in the detail) or `not-ready` (no still, or a newer one is on its way). A failed save leaves the still where it was. |
| `callback save-region(path: string, region: CaptureRegion)` | command | As `save`, for a rectangle of the still, cut to the still; it reports on `save-attempt`. A rectangle with nothing left of it fails `write`. |
| `callback copy()` | command | Makes the whole still the clipboard's selection as `image/png`.<br><br>It needs no read of `Clipboard`. The service serves the picture until another client copies something, as for `Clipboard.set-text`, even after the window and the still are gone. Its attempt (`copy-attempt`, which `copy-region` feeds too) is `busy` until the clipboard has it, then `done`, or `failed`: `write`, `not-ready`, or `failed` when a newer copy took its place. |
| `callback copy-region(region: CaptureRegion)` | command | As `copy`, for a rectangle of the still; it reports on `copy-attempt`. A rectangle with nothing left of it fails `write`. |
| `callback discard()` | command | Drops the still. |

## Use

```slint
import { Capture } from "@atria/capture.slint";
```

Shown in `examples/features/capture`, `examples/cytria`, `examples/gnotria`, `examples/noctria` and 2 more.

How-to: [A screen-share chooser](../../how-to/screen-share-chooser.md), [A screenshot tool](../../how-to/screenshot.md).
