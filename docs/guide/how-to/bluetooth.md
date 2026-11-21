# Bluetooth devices and pairing requests

To list devices with pairing, connecting and discovery, and to answer pairing's questions in a dialog:

```slint
import { Armed, AttemptStatus, KeyboardFocus, Layer, LayerWindow, Logic } from "@atria/lib.slint";
import { Bluetooth, BluetoothDiscovery, BluetoothPairingAgent, BluetoothRequestKind } from "@atria/bluetooth.slint";
import { ListView } from "std-widgets.slint";

export component Agents inherits Logic {
    // pairing's questions reach the shell while this exists
    BluetoothPairingAgent { }
}

export component DevicePanel inherits LayerWindow {
    namespace: "bluetooth";
    starts-hidden: true;
    escape-hides: true;
    background: #303030;
    width: 320px;
    height: 300px;

    // discovery takes airtime from audio: it runs only while this panel is shown
    BluetoothDiscovery { }

    ListView {
        for device in Bluetooth.devices: Rectangle {
            height: 28px;
            Text {
                text: device.alias + (device.connected ? " (connected)" : device.paired ? " (paired)" : "")
                    + (Bluetooth.set-connected-attempt(device.id).status == AttemptStatus.busy ? ", connecting…" : "")
                    + (Bluetooth.set-connected-attempt(device.id).status == AttemptStatus.failed ? ", " + Bluetooth.set-connected-attempt(device.id).failure.detail : "");
                color: white;
            }
            TouchArea {
                clicked => {
                    if device.paired { Bluetooth.set-connected(device.id, !device.connected); }
                    else { Bluetooth.pair(device.id); }
                }
            }
        }
    }
}

// a pairing request: answered once the dialog has been on screen for a moment
export component PairingDialog inherits LayerWindow {
    namespace: "bluetooth-request";
    layer: Layer.overlay;
    keyboard-focus: KeyboardFocus.exclusive;
    starts-hidden: true;
    shown-while: Bluetooth.has-request;
    background: #303030;
    width: 320px;
    height: 140px;

    armed := Armed { key: Bluetooth.request.id; }

    VerticalLayout {
        padding: 6pt;
        spacing: 6pt;
        Text { text: Bluetooth.request.alias; color: white; }
        if Bluetooth.request.kind == BluetoothRequestKind.confirm: Text {
            text: @tr("Does the device show {}?", Bluetooth.request.passkey);
            color: white;
        }
        if Bluetooth.request.kind == BluetoothRequestKind.display-passkey: Text {
            text: @tr("Type {} on the device", Bluetooth.request.passkey);
            color: white;
        }
        HorizontalLayout {
            spacing: 12pt;
            Text {
                text: @tr("accept");
                color: armed.armed ? white : gray;
                TouchArea { clicked => { if armed.armed { Bluetooth.accept(Bluetooth.request.id); } } }
            }
            Text {
                text: @tr("reject");
                color: white;
                TouchArea { clicked => { Bluetooth.reject(Bluetooth.request.id); } }
            }
        }
    }
}
```

**Adapting it**
- To discover devices, place `BluetoothDiscovery {}` in the panel that lists them: it runs while the panel is shown and takes airtime from Bluetooth audio, so place it nowhere else.
- To pair, connect or forget a device, call `Bluetooth.pair`, `set-connected` or `forget` with the device's `id`.
- To show how a call went, read `pair-attempt(id)` or `set-connected-attempt(id)` ([a call's progress and failure](attempts.md)). A pairing the person cancelled fails as `cancelled`: don't show it as an error.
- To answer pairing's questions, place `BluetoothPairingAgent {}` in a `Logic` window and answer `Bluetooth.request` as its `kind` says: `accept` or `reject`, `enter-passkey`, `enter-pin-code`. The kinds that display a code need no answer.
- To turn the radio on or off, use `set-powered` on `Bluetooth.adapter`; read `Bluetooth.rfkill` if it may be blocked.

**Traps**
- Without a `BluetoothPairingAgent`, a pairing that needs a question fails.
- The dialog takes the keyboard, so a stray key must not accept a pairing: use [`Armed`](consent.md) with `key` set to the request id.
- An adapter's setters have no attempt: read `adapter.powered` and the like, and the log has a refusal.

Reference: [`Bluetooth`](../reference/library/Bluetooth.md), [`BluetoothDevice`](../reference/library/BluetoothDevice.md), [`BluetoothRequest`](../reference/library/BluetoothRequest.md), [`BluetoothDiscovery`](../reference/library/BluetoothDiscovery.md), [`BluetoothPairingAgent`](../reference/library/BluetoothPairingAgent.md).
