# Images

A global of the `@atria` library, declared in `images.slint`.

Pictures from files, scaled to the size a config asks for. A path is absolute, or starts with
`~/` for the home directory; a URL or a relative path gives no picture, which is why album art
goes through `Media`'s `art` and not a URL. PNG and JPEG are read, a JPEG turned upright by its
orientation tag, and read again when the file changes while a counting window asks for it.

The sizes are lengths: the picture has that many times the window's scale in pixels.

## Queries

| Signature | Description |
|---|---|
| `pure callback cover(path: string, width: length, height: length) -> image` | The picture at `path` scaled to cover a box of `width` by `height`, its centre kept, for wallpapers. Empty while it loads, and when there's none (no such file, not a PNG or JPEG, too large to decode, a URL or relative path, or a size that is not between 1 and 16384).<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |
| `pure callback contain(path: string, width: length, height: length) -> image` | The picture at `path` scaled down to fit inside a box of `width` by `height`, its aspect kept; a picture that fits already stays as it is. For avatars and album art. Empty while it loads, and when there's none, as `cover`.<br><br>The answer arrives later: until it does, this returns the empty value of its type. A binding that calls this asks while its window counts, and runs again when the answer changes. A call that an `\|\|`, `&&` or `?:` skips asks nothing then: write it before what may skip it, as `Global.query(…) && !other` does. |

## Use

```slint
import { Images } from "@atria/images.slint";
```

Shown in `examples/gnotria`, `examples/greeter`, `examples/noctria`, `examples/features/greetd` and 1 more.

How-to: [A wallpaper](../../how-to/wallpaper.md), [Data from the web](../../how-to/web-data.md).
