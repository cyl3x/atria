# NormalWindow

A component of the `@atria` library, declared in `window.slint`.

A window of the compositor's, an ordinary application window: the compositor places it, gives it
the keyboard and draws its frame if it does. Use it for a dialog or a tiled panel that behaves
like any program's window; a bar, an overlay or anything that must sit above fullscreen windows
stays a `LayerWindow`.

Its `title`, `icon`, and minimum and maximum size (from the root layout) are Slint's own. The
preferred size is the initial one; the compositor's size wins where it names one (tiled,
maximised, resized by the user). Without `floating` the window tiles on tiling
compositors and can be resized; `floating: true` sends the preferred size as both minimum and
maximum, which sway and Hyprland float and centre, and the window can't be resized. Put the content
in a layout, as for a `LayerWindow`.

It takes `namespace` (as the app id), `starts-hidden`, `shown-while`, `linger`, `hide-after`,
`group`, `inhibit-idle`, `key-navigation` and `escape-hides` as `LayerWindow` does, and none of
its placement:
`layer`, `anchors`, `margins`, `exclusive-zone`, `keyboard-focus`, `per-output` and the pointer
regions belong to layer shell. The compositor gives it the keyboard when it maps (a window that
needs keys the user didn't mean for it keeps `Armed`), nothing shows it while the session is
locked, and a window of another program can cover it. `linger` keeps it mapped while it fades,
without clicks; it keeps the keyboard until it unmaps. Closing it from the compositor (the title
bar's button, `swaymsg kill`) hides the window, which then stays hidden until `Shell.show` shows it
again, windows that start shown included. A window that wants to be asked first (unsaved
text, a request to cancel) declares the callback and answers it; Slint has no such callback of its
own in `.slint`, so the component declares it itself:

```slint
callback close-requested() -> CloseResponse;
close-requested => { Polkit.cancel(Polkit.request.id); CloseResponse.hide }
```

A handler answering `CloseResponse.keep` keeps the window shown. `atria msg call` doesn't list
it among the handlers.

```slint
import { NormalWindow } from "@atria/lib.slint";
```

Inherits `Window`.

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `namespace` | `in` | `string` | `"atria"` | The application id compositors match rules against and window lists show, such as `my-settings`. |
| `floating` | `in` | `bool` | | A fixed size at the content's preferred one, so that tiling compositors float and centre the window; read before the window maps, followed afterwards for the size. |
| `decorations` | `in` | [`Decorations`](Decorations.md) | | Who draws the title bar and border; `Decorations.client` unless set. |
| `inhibit-idle` | `in` | `bool` | | Keeps the screen from blanking or locking while the window is shown. |
| `key-navigation` | `in` | `bool` | | As `LayerWindow.key-navigation`. |
| `escape-hides` | `in` | `bool` | | As `LayerWindow.escape-hides`. |
| `starts-hidden` | `in` | `bool` | | As `LayerWindow.starts-hidden`. |
| `linger` | `in` | `duration` | | As `LayerWindow.linger`. |
| `hide-after` | `in` | `duration` | | As `LayerWindow.hide-after`. |
| `group` | `in` | `string` | | As `LayerWindow.group`. |
| `shown-while` | `in` | `bool` | | As `LayerWindow.shown-while`. |
