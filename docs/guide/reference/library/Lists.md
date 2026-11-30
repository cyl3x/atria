# Lists

A global of the `@atria` library, declared in `lists.slint`.

Counting, filtering, finding and sorting a list of the library's rows, which a binding can't
otherwise do. Every callback exists per row type, named for it in `kebab-case`
(`count-toplevel`, `filter-notification`, …), and takes the rows and `conditions`: the
conditions every row must meet (none: all rows). The answers are pure, and a binding that
calls one runs again when the list changes.

Rows are answered as indices, so a config keeps the rows themselves where they are:
`for index in Lists.filter-toplevel(Toplevels.toplevels, [Lists.equals("minimized", "true")]):
Row { window: Toplevels.toplevels[index] }`. The lists a callback returns stay the same model
while their arguments do, and change in place, so a `for` over one keeps the components of
rows that remain.

A config has the callbacks of the row types of the files whose names it imports.

`sorted`, `index-of`, `with` and `without` work on a list of strings: `sorted` orders it (and keeps
it as it is while it doesn't change), `with` and `without` add a value once or remove it, as a list
of pins needs (`Saved.pins = Lists.with(Saved.pins, id)`), and `index-of` steps through it: `items[Math.mod(Lists.index-of(items, current) + 1,
items.length)]` is the item after `current`, and the first one when `current` isn't there.

## Queries

| Signature | Description |
|---|---|
| `pure callback index-of(items: [string], value: string) -> int` | The index of `value` in `items`; -1 when it isn't there. |
| `pure callback sorted(items: [string]) -> [string]` | `items` in order, byte by byte, each as often as it appears. `Lists.sorted(Lists.distinct-T(…))` is the values of a field once each in a stable order, where `distinct-T` alone gives the order of the rows. |
| `pure callback with(items: [string], value: string) -> [string]` | `items` with `value` added at the end when it isn't in it, else `items` as they are; the order is kept. `Saved.pins = Lists.with(Saved.pins, id)` pins an item once. |
| `pure callback without(items: [string], value: string) -> [string]` | `items` without any occurrence of `value`; the order is kept. |
| `pure callback count-application-action(items: [ApplicationAction], conditions: [ListCondition]) -> int` | How many `ApplicationAction` rows of `items` meet every condition. |
| `pure callback filter-application-action(items: [ApplicationAction], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-application-action(items: [ApplicationAction], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-application-action(items: [ApplicationAction], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-application-action(items: [ApplicationAction], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-application-action(items: [ApplicationAction], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-application-entry(items: [ApplicationEntry], conditions: [ListCondition]) -> int` | How many `ApplicationEntry` rows of `items` meet every condition. |
| `pure callback filter-application-entry(items: [ApplicationEntry], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-application-entry(items: [ApplicationEntry], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-application-entry(items: [ApplicationEntry], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-application-entry(items: [ApplicationEntry], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-application-entry(items: [ApplicationEntry], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-audio-device(items: [AudioDevice], conditions: [ListCondition]) -> int` | How many `AudioDevice` rows of `items` meet every condition. |
| `pure callback filter-audio-device(items: [AudioDevice], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-audio-device(items: [AudioDevice], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-audio-device(items: [AudioDevice], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-audio-device(items: [AudioDevice], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-audio-device(items: [AudioDevice], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-audio-port(items: [AudioPort], conditions: [ListCondition]) -> int` | How many `AudioPort` rows of `items` meet every condition. |
| `pure callback filter-audio-port(items: [AudioPort], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-audio-port(items: [AudioPort], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-audio-port(items: [AudioPort], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-audio-port(items: [AudioPort], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-audio-port(items: [AudioPort], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-audio-profile(items: [AudioProfile], conditions: [ListCondition]) -> int` | How many `AudioProfile` rows of `items` meet every condition. |
| `pure callback filter-audio-profile(items: [AudioProfile], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-audio-profile(items: [AudioProfile], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-audio-profile(items: [AudioProfile], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-audio-profile(items: [AudioProfile], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-audio-profile(items: [AudioProfile], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-audio-profile-card(items: [AudioProfileCard], conditions: [ListCondition]) -> int` | How many `AudioProfileCard` rows of `items` meet every condition. |
| `pure callback filter-audio-profile-card(items: [AudioProfileCard], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-audio-profile-card(items: [AudioProfileCard], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-audio-profile-card(items: [AudioProfileCard], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-audio-profile-card(items: [AudioProfileCard], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-audio-profile-card(items: [AudioProfileCard], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-audio-stream(items: [AudioStream], conditions: [ListCondition]) -> int` | How many `AudioStream` rows of `items` meet every condition. |
| `pure callback filter-audio-stream(items: [AudioStream], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-audio-stream(items: [AudioStream], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-audio-stream(items: [AudioStream], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-audio-stream(items: [AudioStream], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-audio-stream(items: [AudioStream], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-backlight-device(items: [BacklightDevice], conditions: [ListCondition]) -> int` | How many `BacklightDevice` rows of `items` meet every condition. |
| `pure callback filter-backlight-device(items: [BacklightDevice], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-backlight-device(items: [BacklightDevice], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-backlight-device(items: [BacklightDevice], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-backlight-device(items: [BacklightDevice], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-backlight-device(items: [BacklightDevice], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-bluetooth-adapter(items: [BluetoothAdapter], conditions: [ListCondition]) -> int` | How many `BluetoothAdapter` rows of `items` meet every condition. |
| `pure callback filter-bluetooth-adapter(items: [BluetoothAdapter], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-bluetooth-adapter(items: [BluetoothAdapter], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-bluetooth-adapter(items: [BluetoothAdapter], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-bluetooth-adapter(items: [BluetoothAdapter], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-bluetooth-adapter(items: [BluetoothAdapter], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-bluetooth-device(items: [BluetoothDevice], conditions: [ListCondition]) -> int` | How many `BluetoothDevice` rows of `items` meet every condition. |
| `pure callback filter-bluetooth-device(items: [BluetoothDevice], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-bluetooth-device(items: [BluetoothDevice], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-bluetooth-device(items: [BluetoothDevice], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-bluetooth-device(items: [BluetoothDevice], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-bluetooth-device(items: [BluetoothDevice], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-blur-region(items: [BlurRegion], conditions: [ListCondition]) -> int` | How many `BlurRegion` rows of `items` meet every condition. |
| `pure callback filter-blur-region(items: [BlurRegion], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-blur-region(items: [BlurRegion], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-blur-region(items: [BlurRegion], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-blur-region(items: [BlurRegion], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-blur-region(items: [BlurRegion], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-clipboard-entry(items: [ClipboardEntry], conditions: [ListCondition]) -> int` | How many `ClipboardEntry` rows of `items` meet every condition. |
| `pure callback filter-clipboard-entry(items: [ClipboardEntry], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-clipboard-entry(items: [ClipboardEntry], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-clipboard-entry(items: [ClipboardEntry], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-clipboard-entry(items: [ClipboardEntry], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-clipboard-entry(items: [ClipboardEntry], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-compositor-keyboard-layout(items: [CompositorKeyboardLayout], conditions: [ListCondition]) -> int` | How many `CompositorKeyboardLayout` rows of `items` meet every condition. |
| `pure callback filter-compositor-keyboard-layout(items: [CompositorKeyboardLayout], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-compositor-keyboard-layout(items: [CompositorKeyboardLayout], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-compositor-keyboard-layout(items: [CompositorKeyboardLayout], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-compositor-keyboard-layout(items: [CompositorKeyboardLayout], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-compositor-keyboard-layout(items: [CompositorKeyboardLayout], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-compositor-window(items: [CompositorWindow], conditions: [ListCondition]) -> int` | How many `CompositorWindow` rows of `items` meet every condition. |
| `pure callback filter-compositor-window(items: [CompositorWindow], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-compositor-window(items: [CompositorWindow], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-compositor-window(items: [CompositorWindow], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-compositor-window(items: [CompositorWindow], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-compositor-window(items: [CompositorWindow], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-compositor-workspace(items: [CompositorWorkspace], conditions: [ListCondition]) -> int` | How many `CompositorWorkspace` rows of `items` meet every condition. |
| `pure callback filter-compositor-workspace(items: [CompositorWorkspace], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-compositor-workspace(items: [CompositorWorkspace], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-compositor-workspace(items: [CompositorWorkspace], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-compositor-workspace(items: [CompositorWorkspace], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-compositor-workspace(items: [CompositorWorkspace], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-gamma-output(items: [GammaOutput], conditions: [ListCondition]) -> int` | How many `GammaOutput` rows of `items` meet every condition. |
| `pure callback filter-gamma-output(items: [GammaOutput], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-gamma-output(items: [GammaOutput], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-gamma-output(items: [GammaOutput], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-gamma-output(items: [GammaOutput], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-gamma-output(items: [GammaOutput], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-greetd-notice(items: [GreetdNotice], conditions: [ListCondition]) -> int` | How many `GreetdNotice` rows of `items` meet every condition. |
| `pure callback filter-greetd-notice(items: [GreetdNotice], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-greetd-notice(items: [GreetdNotice], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-greetd-notice(items: [GreetdNotice], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-greetd-notice(items: [GreetdNotice], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-greetd-notice(items: [GreetdNotice], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-greetd-session(items: [GreetdSession], conditions: [ListCondition]) -> int` | How many `GreetdSession` rows of `items` meet every condition. |
| `pure callback filter-greetd-session(items: [GreetdSession], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-greetd-session(items: [GreetdSession], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-greetd-session(items: [GreetdSession], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-greetd-session(items: [GreetdSession], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-greetd-session(items: [GreetdSession], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-greetd-user(items: [GreetdUser], conditions: [ListCondition]) -> int` | How many `GreetdUser` rows of `items` meet every condition. |
| `pure callback filter-greetd-user(items: [GreetdUser], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-greetd-user(items: [GreetdUser], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-greetd-user(items: [GreetdUser], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-greetd-user(items: [GreetdUser], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-greetd-user(items: [GreetdUser], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-hyprland-special-workspace(items: [HyprlandSpecialWorkspace], conditions: [ListCondition]) -> int` | How many `HyprlandSpecialWorkspace` rows of `items` meet every condition. |
| `pure callback filter-hyprland-special-workspace(items: [HyprlandSpecialWorkspace], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-hyprland-special-workspace(items: [HyprlandSpecialWorkspace], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-hyprland-special-workspace(items: [HyprlandSpecialWorkspace], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-hyprland-special-workspace(items: [HyprlandSpecialWorkspace], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-hyprland-special-workspace(items: [HyprlandSpecialWorkspace], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-hyprland-window(items: [HyprlandWindow], conditions: [ListCondition]) -> int` | How many `HyprlandWindow` rows of `items` meet every condition. |
| `pure callback filter-hyprland-window(items: [HyprlandWindow], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-hyprland-window(items: [HyprlandWindow], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-hyprland-window(items: [HyprlandWindow], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-hyprland-window(items: [HyprlandWindow], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-hyprland-window(items: [HyprlandWindow], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-idle-inhibitor(items: [IdleInhibitor], conditions: [ListCondition]) -> int` | How many `IdleInhibitor` rows of `items` meet every condition. |
| `pure callback filter-idle-inhibitor(items: [IdleInhibitor], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-idle-inhibitor(items: [IdleInhibitor], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-idle-inhibitor(items: [IdleInhibitor], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-idle-inhibitor(items: [IdleInhibitor], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-idle-inhibitor(items: [IdleInhibitor], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-launch-search-item(items: [LaunchSearchItem], conditions: [ListCondition]) -> int` | How many `LaunchSearchItem` rows of `items` meet every condition. |
| `pure callback filter-launch-search-item(items: [LaunchSearchItem], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-launch-search-item(items: [LaunchSearchItem], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-launch-search-item(items: [LaunchSearchItem], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-launch-search-item(items: [LaunchSearchItem], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-launch-search-item(items: [LaunchSearchItem], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-lock-method(items: [LockMethod], conditions: [ListCondition]) -> int` | How many `LockMethod` rows of `items` meet every condition. |
| `pure callback filter-lock-method(items: [LockMethod], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-lock-method(items: [LockMethod], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-lock-method(items: [LockMethod], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-lock-method(items: [LockMethod], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-lock-method(items: [LockMethod], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-lock-notice(items: [LockNotice], conditions: [ListCondition]) -> int` | How many `LockNotice` rows of `items` meet every condition. |
| `pure callback filter-lock-notice(items: [LockNotice], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-lock-notice(items: [LockNotice], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-lock-notice(items: [LockNotice], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-lock-notice(items: [LockNotice], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-lock-notice(items: [LockNotice], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-media-player(items: [MediaPlayer], conditions: [ListCondition]) -> int` | How many `MediaPlayer` rows of `items` meet every condition. |
| `pure callback filter-media-player(items: [MediaPlayer], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-media-player(items: [MediaPlayer], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-media-player(items: [MediaPlayer], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-media-player(items: [MediaPlayer], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-media-player(items: [MediaPlayer], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-network-access-point(items: [NetworkAccessPoint], conditions: [ListCondition]) -> int` | How many `NetworkAccessPoint` rows of `items` meet every condition. |
| `pure callback filter-network-access-point(items: [NetworkAccessPoint], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-network-access-point(items: [NetworkAccessPoint], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-network-access-point(items: [NetworkAccessPoint], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-network-access-point(items: [NetworkAccessPoint], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-network-access-point(items: [NetworkAccessPoint], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-network-active-connection(items: [NetworkActiveConnection], conditions: [ListCondition]) -> int` | How many `NetworkActiveConnection` rows of `items` meet every condition. |
| `pure callback filter-network-active-connection(items: [NetworkActiveConnection], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-network-active-connection(items: [NetworkActiveConnection], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-network-active-connection(items: [NetworkActiveConnection], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-network-active-connection(items: [NetworkActiveConnection], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-network-active-connection(items: [NetworkActiveConnection], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-network-address(items: [NetworkAddress], conditions: [ListCondition]) -> int` | How many `NetworkAddress` rows of `items` meet every condition. |
| `pure callback filter-network-address(items: [NetworkAddress], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-network-address(items: [NetworkAddress], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-network-address(items: [NetworkAddress], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-network-address(items: [NetworkAddress], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-network-address(items: [NetworkAddress], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-network-device(items: [NetworkDevice], conditions: [ListCondition]) -> int` | How many `NetworkDevice` rows of `items` meet every condition. |
| `pure callback filter-network-device(items: [NetworkDevice], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-network-device(items: [NetworkDevice], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-network-device(items: [NetworkDevice], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-network-device(items: [NetworkDevice], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-network-device(items: [NetworkDevice], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-network-saved-connection(items: [NetworkSavedConnection], conditions: [ListCondition]) -> int` | How many `NetworkSavedConnection` rows of `items` meet every condition. |
| `pure callback filter-network-saved-connection(items: [NetworkSavedConnection], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-network-saved-connection(items: [NetworkSavedConnection], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-network-saved-connection(items: [NetworkSavedConnection], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-network-saved-connection(items: [NetworkSavedConnection], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-network-saved-connection(items: [NetworkSavedConnection], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-network-secret-field(items: [NetworkSecretField], conditions: [ListCondition]) -> int` | How many `NetworkSecretField` rows of `items` meet every condition. |
| `pure callback filter-network-secret-field(items: [NetworkSecretField], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-network-secret-field(items: [NetworkSecretField], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-network-secret-field(items: [NetworkSecretField], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-network-secret-field(items: [NetworkSecretField], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-network-secret-field(items: [NetworkSecretField], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-network-secret-request(items: [NetworkSecretRequest], conditions: [ListCondition]) -> int` | How many `NetworkSecretRequest` rows of `items` meet every condition. |
| `pure callback filter-network-secret-request(items: [NetworkSecretRequest], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-network-secret-request(items: [NetworkSecretRequest], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-network-secret-request(items: [NetworkSecretRequest], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-network-secret-request(items: [NetworkSecretRequest], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-network-secret-request(items: [NetworkSecretRequest], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-notification(items: [Notification], conditions: [ListCondition]) -> int` | How many `Notification` rows of `items` meet every condition. |
| `pure callback filter-notification(items: [Notification], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-notification(items: [Notification], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-notification(items: [Notification], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-notification(items: [Notification], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-notification(items: [Notification], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-notification-action(items: [NotificationAction], conditions: [ListCondition]) -> int` | How many `NotificationAction` rows of `items` meet every condition. |
| `pure callback filter-notification-action(items: [NotificationAction], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-notification-action(items: [NotificationAction], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-notification-action(items: [NotificationAction], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-notification-action(items: [NotificationAction], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-notification-action(items: [NotificationAction], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-output-head(items: [OutputHead], conditions: [ListCondition]) -> int` | How many `OutputHead` rows of `items` meet every condition. |
| `pure callback filter-output-head(items: [OutputHead], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-output-head(items: [OutputHead], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-output-head(items: [OutputHead], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-output-head(items: [OutputHead], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-output-head(items: [OutputHead], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-output-mode(items: [OutputMode], conditions: [ListCondition]) -> int` | How many `OutputMode` rows of `items` meet every condition. |
| `pure callback filter-output-mode(items: [OutputMode], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-output-mode(items: [OutputMode], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-output-mode(items: [OutputMode], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-output-mode(items: [OutputMode], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-output-mode(items: [OutputMode], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-pad-controller(items: [PadController], conditions: [ListCondition]) -> int` | How many `PadController` rows of `items` meet every condition. |
| `pure callback filter-pad-controller(items: [PadController], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-pad-controller(items: [PadController], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-pad-controller(items: [PadController], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-pad-controller(items: [PadController], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-pad-controller(items: [PadController], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-pointer-region(items: [PointerRegion], conditions: [ListCondition]) -> int` | How many `PointerRegion` rows of `items` meet every condition. |
| `pure callback filter-pointer-region(items: [PointerRegion], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-pointer-region(items: [PointerRegion], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-pointer-region(items: [PointerRegion], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-pointer-region(items: [PointerRegion], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-pointer-region(items: [PointerRegion], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-polkit-detail(items: [PolkitDetail], conditions: [ListCondition]) -> int` | How many `PolkitDetail` rows of `items` meet every condition. |
| `pure callback filter-polkit-detail(items: [PolkitDetail], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-polkit-detail(items: [PolkitDetail], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-polkit-detail(items: [PolkitDetail], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-polkit-detail(items: [PolkitDetail], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-polkit-detail(items: [PolkitDetail], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-polkit-identity(items: [PolkitIdentity], conditions: [ListCondition]) -> int` | How many `PolkitIdentity` rows of `items` meet every condition. |
| `pure callback filter-polkit-identity(items: [PolkitIdentity], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-polkit-identity(items: [PolkitIdentity], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-polkit-identity(items: [PolkitIdentity], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-polkit-identity(items: [PolkitIdentity], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-polkit-identity(items: [PolkitIdentity], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-polkit-notice(items: [PolkitNotice], conditions: [ListCondition]) -> int` | How many `PolkitNotice` rows of `items` meet every condition. |
| `pure callback filter-polkit-notice(items: [PolkitNotice], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-polkit-notice(items: [PolkitNotice], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-polkit-notice(items: [PolkitNotice], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-polkit-notice(items: [PolkitNotice], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-polkit-notice(items: [PolkitNotice], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-power-device(items: [PowerDevice], conditions: [ListCondition]) -> int` | How many `PowerDevice` rows of `items` meet every condition. |
| `pure callback filter-power-device(items: [PowerDevice], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-power-device(items: [PowerDevice], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-power-device(items: [PowerDevice], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-power-device(items: [PowerDevice], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-power-device(items: [PowerDevice], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-privacy-use(items: [PrivacyUse], conditions: [ListCondition]) -> int` | How many `PrivacyUse` rows of `items` meet every condition. |
| `pure callback filter-privacy-use(items: [PrivacyUse], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-privacy-use(items: [PrivacyUse], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-privacy-use(items: [PrivacyUse], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-privacy-use(items: [PrivacyUse], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-privacy-use(items: [PrivacyUse], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-session-action(items: [SessionAction], conditions: [ListCondition]) -> int` | How many `SessionAction` rows of `items` meet every condition. |
| `pure callback filter-session-action(items: [SessionAction], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-session-action(items: [SessionAction], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-session-action(items: [SessionAction], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-session-action(items: [SessionAction], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-session-action(items: [SessionAction], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-session-inhibitor(items: [SessionInhibitor], conditions: [ListCondition]) -> int` | How many `SessionInhibitor` rows of `items` meet every condition. |
| `pure callback filter-session-inhibitor(items: [SessionInhibitor], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-session-inhibitor(items: [SessionInhibitor], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-session-inhibitor(items: [SessionInhibitor], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-session-inhibitor(items: [SessionInhibitor], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-session-inhibitor(items: [SessionInhibitor], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-sway-output(items: [SwayOutput], conditions: [ListCondition]) -> int` | How many `SwayOutput` rows of `items` meet every condition. |
| `pure callback filter-sway-output(items: [SwayOutput], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-sway-output(items: [SwayOutput], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-sway-output(items: [SwayOutput], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-sway-output(items: [SwayOutput], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-sway-output(items: [SwayOutput], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-sway-window(items: [SwayWindow], conditions: [ListCondition]) -> int` | How many `SwayWindow` rows of `items` meet every condition. |
| `pure callback filter-sway-window(items: [SwayWindow], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-sway-window(items: [SwayWindow], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-sway-window(items: [SwayWindow], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-sway-window(items: [SwayWindow], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-sway-window(items: [SwayWindow], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-system-process(items: [SystemProcess], conditions: [ListCondition]) -> int` | How many `SystemProcess` rows of `items` meet every condition. |
| `pure callback filter-system-process(items: [SystemProcess], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-system-process(items: [SystemProcess], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-system-process(items: [SystemProcess], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-system-process(items: [SystemProcess], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-system-process(items: [SystemProcess], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-system-sensor(items: [SystemSensor], conditions: [ListCondition]) -> int` | How many `SystemSensor` rows of `items` meet every condition. |
| `pure callback filter-system-sensor(items: [SystemSensor], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-system-sensor(items: [SystemSensor], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-system-sensor(items: [SystemSensor], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-system-sensor(items: [SystemSensor], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-system-sensor(items: [SystemSensor], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-toplevel(items: [Toplevel], conditions: [ListCondition]) -> int` | How many `Toplevel` rows of `items` meet every condition. |
| `pure callback filter-toplevel(items: [Toplevel], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-toplevel(items: [Toplevel], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-toplevel(items: [Toplevel], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-toplevel(items: [Toplevel], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-toplevel(items: [Toplevel], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-tray-item(items: [TrayItem], conditions: [ListCondition]) -> int` | How many `TrayItem` rows of `items` meet every condition. |
| `pure callback filter-tray-item(items: [TrayItem], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-tray-item(items: [TrayItem], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-tray-item(items: [TrayItem], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-tray-item(items: [TrayItem], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-tray-item(items: [TrayItem], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-tray-menu-entry(items: [TrayMenuEntry], conditions: [ListCondition]) -> int` | How many `TrayMenuEntry` rows of `items` meet every condition. |
| `pure callback filter-tray-menu-entry(items: [TrayMenuEntry], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-tray-menu-entry(items: [TrayMenuEntry], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-tray-menu-entry(items: [TrayMenuEntry], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-tray-menu-entry(items: [TrayMenuEntry], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-tray-menu-entry(items: [TrayMenuEntry], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure callback count-workspace(items: [Workspace], conditions: [ListCondition]) -> int` | How many `Workspace` rows of `items` meet every condition. |
| `pure callback filter-workspace(items: [Workspace], conditions: [ListCondition]) -> [int]` | The indices of the rows that meet every condition, in the list's order. |
| `pure callback find-workspace(items: [Workspace], conditions: [ListCondition]) -> int` | The index of the first row that meets every condition; -1 when none does. |
| `pure callback sort-workspace(items: [Workspace], conditions: [ListCondition], field: string, descending: bool) -> [int]` | The indices of the rows that meet every condition, ordered by `field`; rows that tie stay in the list's order, also when `descending`. |
| `pure callback distinct-workspace(items: [Workspace], conditions: [ListCondition], field: string) -> [string]` | The values `field` takes in the rows that meet every condition, as text and once each, in order of first appearance. |
| `pure callback aggregate-workspace(items: [Workspace], conditions: [ListCondition], field: string, kind: ListAggregate) -> float` | `kind` of the number `field` over the rows that meet every condition; 0 when none does or the field isn't a number. |
| `pure function equals(field: string, value: string) -> ListCondition` | `field` equals `value`. |
| `pure function differs(field: string, value: string) -> ListCondition` | `field` differs from `value`. |
| `pure function less(field: string, value: string) -> ListCondition` | `field` is less than `value`. |
| `pure function at-most(field: string, value: string) -> ListCondition` | `field` is at most `value`. |
| `pure function greater(field: string, value: string) -> ListCondition` | `field` is greater than `value`. |
| `pure function at-least(field: string, value: string) -> ListCondition` | `field` is at least `value`. |
| `pure function one-of(field: string, values: [string]) -> ListCondition` | `field` equals any of `values`. |
| `pure function none-of(field: string, values: [string]) -> ListCondition` | `field` equals none of `values`: the negation of `one-of`. A row without the field never holds, as for every condition. |
| `pure function matches(field: string, pattern: string) -> ListCondition` | `field`, as text, matches the regular expression `pattern` anywhere. A pattern that doesn't compile matches nothing, and the running shell logs it once. |
| `pure function contains(field: string, text: string) -> ListCondition` | `field`, as text, contains `text`, whatever the case. |
| `pure function either(group: int, condition: ListCondition) -> ListCondition` | `condition`, joined with the other conditions of the same nonzero group by "or". |

## Use

```slint
import { Lists } from "@atria/lib.slint";
```

Shown in `examples/features/lists`, `examples/cytria`, `examples/gnotria`, `examples/greeter` and 6 more.

How-to: [A list from a service](../../how-to/service-list.md).
