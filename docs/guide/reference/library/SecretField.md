# SecretField

A component of the `@atria` library, declared in `input.slint`.

A text field for a secret that doesn't stay: a password, a passphrase, a PIN. It is a
`TextInput`, so it takes every property of one (`color`, `font-size`, `enabled`, size and
position) and has no look: a config draws the frame around it. Its input type is `password`
by default.

The text is cleared when
- the field's `submitted` handler has run (Return, `accepted` of a `TextInput`);
- its window is asked to hide (`Surface.visible` turns false);
- `clear-after` has passed without an edit (10 s by default; `0ms` never);
- `key` changes, such as the id of the request the secret answers.

It keeps no copy: the text is the field's `text` and what `submitted` hands to the handler,
and nothing here stores it in a property. Don't bind `text` to a property of your own
(`text <=> root.typed`): that copy outlives the field's clearing rules; read `field.text` where
you send it, and call `field.clear()` after sending by a button.

Slint doesn't focus a disabled field and never gives the focus back, so the field does: one that
had the keyboard focus when its `enabled` turned false takes it back when `enabled` turns true
again, and one with `autofocus` takes it when it is created enabled and whenever `enabled`
turns true, also if it never had it (a lock window made while the session isn't locked yet). A
lock window needs no handler of its own for the wait after wrong passwords.

`accepted` and `edited` are the field's own: a handler set on them replaces the clearing.
Use `submitted(secret)` for Return, and `typed()` for an edit.

```slint
import { SecretField } from "@atria/lib.slint";
```

Inherits `TextInput`.

## Properties

| Name | Direction | Type | Default | Description |
|---|---|---|---|---|
| `clear-after` | `in` | `duration` | `10s` | How long the text stays without an edit; `0ms` keeps it until another rule clears it. |
| `autofocus` | `in` | `bool` | | Whether the field takes the focus when it is created enabled and whenever `enabled` turns true. Without it only a field that had the focus takes it back. |
| `key` | `in` | `string` | | A change of this clears the text, for a field that answers one request after another. |

## Callbacks

| Signature | Description |
|---|---|
| `callback submitted(secret: string)` | Return was pressed with `secret` as the text; it is cleared when the handler returns. |
| `callback typed()` | The user edited the text. |

## Functions

| Signature | Description |
|---|---|
| `function clear()` | Empties the field. Call it after sending the text by a button. |
