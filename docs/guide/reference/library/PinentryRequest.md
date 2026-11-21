# PinentryRequest

A struct of the `@atria` library, declared in `pinentry.slint`.

A question gpg-agent asks the user.

```slint
import { PinentryRequest } from "@atria/pinentry.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Counts up with every request, as text: clear the fields when it changes, since gpg asks again after a wrong passphrase. |
| `mode` | [`PinentryMode`](PinentryMode.md) | What the request asks of the user. |
| `title` | `string` | The window's title, such as `Unlock the key`; empty where gpg gave none. |
| `description` | `string` | What the request is about, such as the key being unlocked, possibly several lines. |
| `error` | `string` | What gpg-agent said for this prompt, such as `Bad Passphrase (try 2 of 3)` where it asks again after a refusal; empty for none. It can come with a request nobody answered. |
| `prompt` | `string` | The label of the passphrase field, such as `Passphrase:`, in the user's language where gpg-agent translates it; empty where gpg gave none. |
| `ok-label` | `string` | The OK button's label, in the user's language where gpg-agent translates it; empty where gpg gave none: use your own wording. |
| `cancel-label` | `string` | The cancel button's label, in the user's language where gpg-agent translates it; empty where gpg gave none. |
| `has-requested-by` | `bool` | Whether the request came with gpg-agent's `owner`. A request without it didn't come through gpg-agent: say so in the dialog, since anything of the user's can ask. |
| `requested-by` | `string` | The process that asked gpg-agent, such as `gpg` or `git`, as gpg-agent names it; meaningful while `has-requested-by`. It is gpg-agent's word, read by the shell from `/proc`: a hint to show, never a check. |
| `cancel-offered` | `bool` | Whether the request has a cancel button: false for a `message`. |
| `has-not-ok-label` | `bool` | Whether the request has a third button, a `confirm` that can be declined as well as cancelled. |
| `not-ok-label` | `string` | The third button's label while `has-not-ok-label`. |
| `has-repeat-prompt` | `bool` | Whether the request is for a new passphrase, typed twice: `answer` takes both. |
| `repeat-prompt` | `string` | The label of the second field while `has-repeat-prompt`. |
| `has-quality-bar` | `bool` | Whether the request has a passphrase strength bar: `check-quality` fills `quality`. |
| `quality-bar` | `string` | The bar's label while `has-quality-bar`, such as `Quality:`. |
| `has-quality` | `bool` | Whether gpg has scored the passphrase typed so far. |
| `quality` | `float` | How good the passphrase is, 0 to 1, while `has-quality`. |
| `quality-poor` | `bool` | Whether gpg scored the passphrase as poor; `quality` is then how poor. |
| `has-timeout-end` | `bool` | Whether the request gives up by itself. |
| `timeout-end` | `float` | When the request gives up, as seconds since the Unix epoch (`Clock.now`'s unit), while `has-timeout-end`. |
| `store-offered` | `bool` | Whether the dialog may offer to save the passphrase in the password manager: a `pin` request that isn't for a new passphrase, which gpg-agent allows an external cache for, with a Secret Service present. Pass the choice to `answer`'s `store`. |
