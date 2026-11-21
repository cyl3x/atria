# InputMethodPurpose

An enum of the `@atria` library, declared in `inputmethod.slint`.

What a text field says it wants to be filled with (`zwp_text_input_v3`'s content purpose).

```slint
import { InputMethodPurpose } from "@atria/inputmethod.slint";
```

## Values

- `normal`: Free-form text.
- `alpha`: Letters only.
- `digits`: Digits only.
- `number`: A number, possibly with a sign and a decimal separator.
- `phone`: A phone number.
- `url`: A URL.
- `email`: An email address.
- `name`: A person's name.
- `password`: A password: the field's text is hidden, and its surrounding text is never shown here.
- `pin`: A PIN: digits that are hidden, treated as a password.
- `date`: A date.
- `time`: A time.
- `datetime`: A date and a time.
- `terminal`: A terminal, where text isn't composed.
