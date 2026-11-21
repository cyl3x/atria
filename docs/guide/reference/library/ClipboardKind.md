# ClipboardKind

An enum of the `@atria` library, declared in `clipboard.slint`.

What a selection is, by the formats it offers.

```slint
import { ClipboardKind } from "@atria/clipboard.slint";
```

## Values

- `text`: Offers a plain text format, which was read.
- `image`: Offers an image and no text: only its size was read.
- `other`: Offers neither, files for example: nothing was read.
- `secret`: Marked secret by a password manager (`x-kde-passwordManagerHint`): not read, not kept.
