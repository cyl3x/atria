# PolkitRequest

A struct of the `@atria` library, declared in `polkit.slint`.

A request polkit asks the user to authorize.

```slint
import { PolkitRequest } from "@atria/polkit.slint";
```

## Fields

| Field | Type | Description |
|---|---|---|
| `id` | `string` | Counts up with every request, as text. `answer`, `select-identity` and `cancel` take it, and a call for another request does nothing: polkitd may replace the request while the user types. Clear the answer field when it changes. |
| `phase` | [`PolkitPhase`](PolkitPhase.md) | Where the request is. |
| `action-id` | `string` | What polkit asks to authorize, such as `org.freedesktop.policykit.exec`. |
| `message` | `string` | The text polkit gives for the action, such as `Authentication is needed to run `/bin/true` as the super user`. |
| `icon-name` | `string` | The action's icon name, for `Icons.icon`; empty when it has none. |
| `details` | \[[`PolkitDetail`](PolkitDetail.md)\] | What else polkit knows about the request, sorted by key. |
| `identities` | \[[`PolkitIdentity`](PolkitIdentity.md)\] | The users who may authenticate the request, in polkit's order; never empty. |
| `identity-id` | `string` | The `id` of the user being authenticated: the user the shell runs as where the request allows it, else the first identity. |
| `prompt` | `string` | PAM's question while `prompt`, such as `Password:`; empty otherwise. |
| `prompt-secret` | `bool` | Whether the answer to `prompt` is hidden, as a password's is. |
| `notices` | \[[`PolkitNotice`](PolkitNotice.md)\] | What PAM said during the request, oldest first: what a fingerprint reader or a security key asks for, or what went wrong. Empty again once an answer was sent, and after another identity is picked. |
| `failures` | `int` | How many answers PAM refused since this identity was chosen; 0 again after another identity is picked or the session was locked. The helper asks again after each refusal. The wrong-password notice is the config's: polkit's helper sends no message for a refusal, as GNOME's and `pkttyagent`'s agents write their own. Show one, translated, while `failures` is above 0 and `phase` isn't `checking`; `answer-attempt` of this request is `failed` as `wrong-secret` meanwhile. |
