# ListCompare

An enum of the `@atria` library, declared in `lists.slint`.

How a condition compares a row's field with its value. Text compares byte by byte, numbers by
size, `false` is before `true`, and a value of an enum is its variant's name. `one-of`,
`none-of`, `matches`, `contains` and `contains-words` are not orderings: see their helpers in `Lists`.

```slint
import { ListCompare } from "@atria/lib.slint";
```

## Values

- `equals`: The field equals `value`.
- `differs`: The field differs from `value`.
- `less`: The field is less than `value`.
- `at-most`: The field is at most `value`.
- `greater`: The field is greater than `value`.
- `at-least`: The field is at least `value`.
- `one-of`: The field equals any of `values`.
- `none-of`: The field equals none of `values`.
- `matches`: The field, as text, matches the regular expression `value` anywhere.
- `contains`: The field, as text, contains `value`, whatever the case.
- `contains-words`: The field, as text, contains every word of `value`, in any order and whatever the case.
