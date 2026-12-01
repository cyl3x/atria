# A password dialog for NetworkManager

The dialog NetworkManager's secret requests show: a first password, a wrong one asked again, and the fields of an 802.1X connection.

```slint
import { KeyboardFocus, Layer, LayerWindow, Logic, SecretField } from "@atria/lib.slint";
import { Network, NetworkSecretAgent, NetworkSecretReason } from "@atria/network.slint";

// NetworkManager asks the shell for secrets only while the agent exists
export component Agents inherits Logic {
    NetworkSecretAgent { }
}

export component PasswordDialog inherits LayerWindow {
    namespace: "network-secret";
    layer: Layer.overlay;
    keyboard-focus: KeyboardFocus.exclusive;
    starts-hidden: true;
    shown-while: Network.has-secret-request;
    background: #303030;
    width: 320px;
    height: 140px;

    VerticalLayout {
        padding: 6pt;
        spacing: 6pt;
        if Network.has-secret-request: Text {
            text: Network.secret-request.connection.name;
            color: white;
        }
        if Network.secret-request.reason == NetworkSecretReason.rejected: Text {
            text: @tr("The password was refused. Try again.");
            color: red;
        }
        // `key` clears the field when another request arrives
        if Network.has-secret-request: SecretField {
            color: white;
            autofocus: true;
            key: Network.secret-request.id;
            input-type: Network.secret-request.fields[0].secret ? InputType.password : InputType.text;
            submitted(secret) => { Network.answer-secret-request(Network.secret-request.id, [secret]); }
        }
        Text {
            text: @tr("cancel");
            color: #bbbbbb;
            TouchArea { clicked => { Network.cancel-secret-request(Network.secret-request.id); } }
        }
    }
}
```

- **The agent** is `NetworkSecretAgent {}` in a `Logic` window: the shell is NetworkManager's secret agent while it exists. Without one NetworkManager fails a connection that needs a secret at once. Secrets are asked every time and the shell keeps none.
- **`Network.secret-request`** is the oldest request that waits, while `Network.has-secret-request`; show the dialog with `shown-while: Network.has-secret-request`. `Network.queued-secret-requests` are the ones behind it, oldest first, and the next moves up when this one is answered or cancelled. Their `id`s stay while a request waits.
- **A request** has the `connection` it is for, the `setting` that needs the secret, a `reason` (`missing`, or `rejected` after a wrong one: ask again and say so) and `fields`: each with an `id`, a `label` and whether it is `secret`.
- **Answering.** `answer-secret-request(secret-request-id, values)` takes one value per field, in the order of `fields`; `cancel-secret-request(secret-request-id)` tells NetworkManager the user refused. An 802.1X connection has several fields (an identity and a password): loop over `fields` and collect the values before answering.
- **The field** is a [`SecretField`](lock-screen.md): `key: request.id` clears it when a new request arrives. A dialog that must not act on a stray key adds [`Armed`](consent.md).

Reference: [`Network`](../reference/library/Network.md).
