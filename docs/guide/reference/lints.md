# Lints

Every rule of `atria check`, by the name `// atria: allow(<rule>)` takes. Each is a warning that `atria check --deny-warnings` turns into exit code 1. What each finds, an example and the fix are in the [lints guide](../lints.md); the names are stable like the rest of the public interface.

| Rule | Group | Finds |
|---|---|---|
| [`activity-missing`](../lints.md#activity-missing) | Demand | A list that is filled only while a window places an element stays empty: no window places it. |
| [`activity-outside-logic`](../lints.md#activity-outside-logic) | Demand | A server or an agent is placed in a window that is not a `Logic` window and stops when that window hides. |
| [`query-in-handler`](../lints.md#query-in-handler) | Demand | A query is made in a handler, directly or through a property only handlers read, and gives its pending value. |
| [`action-argument-refused`](../lints.md#action-argument-refused) | Demand | An action is called with literal arguments its definition refuses, so the call does nothing. |
| [`event-unknown`](../lints.md#event-unknown) | Events | A callback is spelled almost like an event of a global but is none of its events, so no service calls it. |
| [`event-signature`](../lints.md#event-signature) | Events | An event is declared with other argument types than the service passes. |
| [`shown-while-starts-shown`](../lints.md#shown-while-starts-shown) | Windows | `shown-while` on a window that starts shown does nothing. |
| [`shown-while-reads-watched`](../lints.md#shown-while-reads-watched) | Windows | `shown-while` built on a watched or rate-driven property cannot change while the window is hidden. |
| [`reveal-edge-without-edge`](../lints.md#reveal-edge-without-edge) | Windows | `reveal-edge` on a window anchored to no single edge does nothing. |
| [`lock-transparent`](../lints.md#lock-transparent) | Windows | A lock window's `background` is not opaque, so the lock shows no desktop. |
| [`timer-while-hidden`](../lints.md#timer-while-hidden) | Cost | A `Timer` or an endless animation keeps running while its window is hidden. |
| [`timer-restarted-while-stopped`](../lints.md#timer-restarted-while-stopped) | Cost | `restart()` on a timer that nothing starts does nothing. |
| [`size-animated`](../lints.md#size-animated) | Cost | `width` or `height` of an element in a layout is animated, directly or through a property it follows, so the layout runs again every frame. |
| [`for-long`](../lints.md#for-long) | Cost | A plain `for` builds a row for every entry of a list that can grow long, outside a `ListView`. |
| [`measure-while-hidden`](../lints.md#measure-while-hidden) | Cost | An invisible element kept only to measure it holds its parent at least as large as itself. |
| [`rate-overridden`](../lints.md#rate-overridden) | Cost | A rate ask `<property>-every(interval)` has no effect: another read of the property in its window asks a shorter interval. |
| [`transform-not-drawn`](../lints.md#transform-not-drawn) | Cost | `transform-rotation` or `transform-scale` is bound, and the software renderer, the default, does not draw it. |
| [`backdrop-blur-not-drawn`](../lints.md#backdrop-blur-not-drawn) | Cost | `backdrop-blur` is bound, and the software renderer, the default, does not draw it. |
| [`call-per-frame`](../lints.md#call-per-frame) | Cost | A binding that reads `animation-tick()` calls a `pure function` with arguments that don't change, which runs on every frame for nothing. |
| [`text-transform-uncached`](../lints.md#text-transform-uncached) | Cost | A `Text` under an animated `transform-rotation` or `transform-scale` is drawn again on every frame, as no `cache-rendering-hint: true` layer holds it. |
| [`bound-assigned`](../lints.md#bound-assigned) | Bindings and lists | An assignment, the config's or a component's to its own property, removes the binding of a property that depends on others. |
| [`list-field-unknown`](../lints.md#list-field-unknown) | Bindings and lists | A literal field name of a `Lists` condition or `field` argument that the row type does not have matches nothing. |
| [`list-pattern-invalid`](../lints.md#list-pattern-invalid) | Bindings and lists | A literal pattern of a `Lists.matches` condition that is not a regular expression matches nothing. |
| [`allow-unused`](../lints.md#allow-unused) | Bindings and lists | An `allow` comment names no rule, or silences nothing. |
| [`secret-field-handler-replaced`](../lints.md#secret-field-handler-replaced) | Library elements | An `accepted` or `edited` handler on a `SecretField` replaces its clearing, and the secret stays in the field. |
| [`click-area-handler-replaced`](../lints.md#click-area-handler-replaced) | Library elements | A `pointer-event` or `scroll-event` handler on a `ClickArea` replaces what makes its callbacks work. |
| [`focus-scope-over-areas`](../lints.md#focus-scope-over-areas) | Input | A `FocusScope` that fills its parent lies over the areas before it and takes their first press. |
