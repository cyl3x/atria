# ListCondition

A struct of the `@atria` library, declared in `lists.slint`.

A test of a row: its field `field` (a field's name in `kebab-case`) compared with `value`. The
value is text, read as the field's own type: a number such as `"3"` or `"0.5"` for a number
(`"\{count}"` writes one), `"true"` or `"false"` for a `bool`, a variant's name for an enum. A
value that can't be read that way is equal to nothing. A field the rows don't have never holds.
A literal needs only the fields its comparison reads; the helpers of `Lists` write them.

```slint
import { ListCondition } from "@atria/lib.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `field` | `string` | The row's field to test, named in `kebab-case`. |
| `compare` | [`ListCompare`](ListCompare.md) | How the field is compared with `value`. |
| `value` | `string` | What the field is compared with, as text read as the field's own type; the pattern of `matches` and the text of `contains`. |
| `values` | \[`string`\] | What `one-of` and `none-of` compare the field with: `one-of` holds when the field equals any of them, `none-of` when it equals none. |
| `either` | `int` | The group of conditions joined by "or": the conditions that share a nonzero group hold when any one of them does. Groups, and the conditions of group 0, are joined by "and". |
