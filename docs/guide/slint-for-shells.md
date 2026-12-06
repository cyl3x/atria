# Slint for shells

The parts of Slint a config uses, on one page, each with a link to Slint's own documentation. It is the page to read when [getting started](getting-started.md) or the [tutorial](tutorial/README.md) uses a word you do not know.

A config is Slint with three additions: windows (`LayerWindow` and the other kinds), services (globals imported from `@atria/...`), and a few rules about when things update ([concepts](concepts.md)). Logic and state live in the runtime; a config draws and forwards events.

This complete config uses most of the page:

```slint
import { ExclusiveZone, LayerWindow } from "@atria/lib.slint";
import { Palette } from "std-widgets.slint";

global Tokens {
    out property <length> gap: 6pt;
}

component Chip inherits Rectangle {
    in property <string> label;
    in property <bool> active;
    callback clicked();

    accessible-role: button;
    accessible-label: root.label;
    accessible-action-default => { root.clicked(); }
    background: root.active ? Palette.accent-background : transparent;

    Text { text: root.label; }
    TouchArea { clicked => { root.clicked(); } }
}

export component Bar inherits LayerWindow {
    namespace: "bar";
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;
    background: Palette.background;

    in-out property <int> selected: 1;

    HorizontalLayout {
        padding: Tokens.gap;
        spacing: Tokens.gap;

        for number in [1, 2, 3]: Chip {
            label: @tr("{}", number);
            active: number == root.selected;
            clicked => { root.selected = number; }
        }
        if root.selected > 1: Text { text: @tr("not the first"); }
    }
}
```

## Components and `inherits`

`component Chip inherits Rectangle { ... }` makes an element of your own on top of a built-in one. `export component Bar inherits LayerWindow` makes a window: the runtime shows every exported component that inherits a window kind. A component that takes children places them with `@children` ([container components](https://docs.slint.dev/docs/slint/reference/language/container-components/); `parent` in such a child is [lexical](#parent-is-lexical)).

A bigger config splits into files that `shell.slint` imports, and `settings.toml` fills the config's own globals ([settings](concepts.md#state-saved-and-settings)):

```slint
// fragment: shell.slint, with chip.slint beside it
import { ExclusiveZone, LayerWindow } from "@atria/lib.slint";
import { Chip } from "chip.slint";

export global Settings {
    in property <string> title: "Shell";
}

export component Bar inherits LayerWindow {
    namespace: "bar";
    anchors: { top: true, left: true, right: true };
    exclusive-zone: ExclusiveZone.auto;

    Chip { label: Settings.title; }
}
```

```slint
// fragment: chip.slint
export component Chip inherits Rectangle {
    in property <string> label;

    Text { text: root.label; }
}
```

```toml
# settings.toml
title = "Work"
```

## Properties: `in`, `out` and `in-out`

`in property <string> label;` is set from outside, `out` is read from outside, `in-out` both, and none of them means private. Declare the direction on everything a component shows to its parent ([properties](https://docs.slint.dev/docs/slint/reference/language/properties/#property-declaration)).

## Binding and assignment

`active: number == root.selected;` is a binding: the property follows what it reads. `root.selected = number;` inside a callback is a one-off assignment, and it removes the binding of that property ([`bound-assigned`](lints.md#bound-assigned)).

That matters for service values. Most std widgets assign their own property when used: a `Switch` or `CheckBox` toggles `checked`, and a `Slider` sets `value`. Bind `checked: Network.wireless-enabled` and the first click replaces the binding, so the switch stops following the service ([overwritten bindings](https://docs.slint.dev/docs/slint/reference/language/evaluation-and-purity/#overwritten-bindings)). Write the click instead: show the service value, and call the service's action from `clicked`. The service answers with the new value, and the binding shows it. [`ClickArea`](reference/library/ClickArea.md) is a `TouchArea` made for this.

A binding runs when something reads it. A property bound to a query that only a handler reads is first evaluated in that handler, which gets the pending value. Read the property where the window shows it as well, and the query starts when the window shows. The run dialog binds `failed`, which asks `Exec.result`, in its caption (`examples/gnotria/run-dialog.slint`), and the timer that reads it later sees the real result. [`query-in-handler`](lints.md#query-in-handler) reports it.

## Callbacks, `pure` callbacks and functions

`callback clicked();` is how a component tells its parent something happened; the parent writes `clicked => { ... }`. A callback that is `pure` is called in a binding. That is how the five verbs divide ([concepts](concepts.md#the-five-verbs)): an action is an impure callback, called from handlers only; a query is a pure callback of a service, called in bindings; a `pure function` of your own computes at once ([purity](https://docs.slint.dev/docs/slint/reference/language/evaluation-and-purity/#purity)). A public callback of a window is also a handler that `atria msg call` runs ([a key that opens a window](how-to/key-binding.md)).

A callback's handler cannot declare properties of its own, and Slint reports a syntax error where `property` appears in it. A `pure function` computes the intermediate values, as `slice` does in `examples/cytria/lib/wheel.slint`.

## `for` and `if`

`for number in [1, 2, 3]: Chip { ... }` makes one element per row of a list, and services give lists such as `Compositor.workspaces`. `if condition: Element { }` creates the element only while the condition holds ([repetition and conditional elements](https://docs.slint.dev/docs/slint/reference/language/repetition-and-conditional-elements/)). It is not `visible: false`, which keeps the element's reads counting ([concepts](concepts.md#lifetime-by-reference-work-by-use)).

`for` and `if` have [four limits](#limits-of-for-and-if).

## Layouts and `x`/`y`

`HorizontalLayout` and `VerticalLayout` place their children and give a window its size; `padding` and `spacing` exist only on them. Use `x` and `y` for overlays only ([layouts](https://docs.slint.dev/docs/slint/guide/language/coding/positioning-and-layouts/)). A window is as large as its content, and a layout made by `if` or `for` counts like any other.

Where an element goes without `x`, `y` or a size has [a trap](#where-an-element-goes); measuring an element and a size that reads its own layout have [another](#measuring-and-binding-loops), and so do [equal columns](#equal-columns).

## Globals

A `global` is one set of properties and callbacks. Services are globals (`Audio`, `Clock`), and so is a `Theme` of your own ([globals](https://docs.slint.dev/docs/slint/reference/language/globals/)). A global of yours is a separate copy in each window: what windows must share goes in one named `State` ([globals per window](concepts.md#globals-are-per-window)). A global [cannot animate](#a-global-cannot-animate).

## `animate`

`animate opacity { duration: 150ms; }` inside an element makes every change of that property run over the duration. Animate `x`, `y`, `opacity` and colours, and not `width` or `height`, which lay the window out on every frame ([`size-animated`](lints.md#size-animated), [animations](https://docs.slint.dev/docs/slint/guide/language/coding/animation/)). A window's exit needs `linger` ([animating a window](window-behaviour.md#animating-a-window-in-and-out)).

An animation inside `states` has [a rule of its own](#animations-inside-states).

## Text for people: `@tr` and interpolation

`@tr("{} %", value)` marks a string for translation and puts values at the `{}`. In a config that is translated, text is not joined with `+` where it is shown, because translators cannot reorder it (the how-to snippets are not translated and may join) ([translations](https://docs.slint.dev/docs/slint/guide/development/translations/)). Outside `@tr`, `"\{x}"` puts an expression into a string.

## `accessible-*`

A control built from a `Rectangle` and a `TouchArea` is invisible to screen readers and to tests until it says what it is: `accessible-role`, `accessible-label` and `accessible-action-default` ([accessibility](https://docs.slint.dev/docs/slint/reference/common/#accessible-role)).

A component with a `text` property needs [a spelling](#accessible-role-text) for the role.

## Slint traps in a shell

What goes wrong once a config grows, with the fix of each. A Slint error that [troubleshooting](troubleshooting.md) does not explain is often one of these.

### `parent` is lexical

In a child written where a component is used, `parent` names the element that holds the child in that file, not the frame inside the component where `@children` puts it. A panel component that sizes its children by `parent.width` therefore measures the wrong element. Name the frame and read `list.width`, as the `column` of `examples/cytria/lib/layout.slint` does.

### Where an element goes

- **Outside a layout,** an element without `x` or `y` is centred in its parent, and a `Rectangle`, a layout or a component without `width` or `height` takes its parent's size. A layout inside a `Rectangle` therefore fills it, and `x: (parent.width - self.width) / 2` on it is 0: give it `width: self.preferred-width` first.
- **Inside a layout,** the layout sets every child's `x` and `y`; an `x` written there is overwritten. Across the layout, a child of fixed size sits at the start: `cross-axis-alignment: center` on the layout, or `cross-axis-self-alignment` on the child, places it without a wrapper.

### Limits of `for` and `if`

- A `for` body cannot be an `if` (`for x in list: if x > 1: Text { }` is a syntax error). Put the `if` inside the repeated element.
- A `ListView` takes one `for` as its only child (`atria check` reports more).
- An expression cannot loop over a model, so a config cannot pack rows from a list by summing widths. Compute the grid from the count with arithmetic, as the overview of `examples/gnotria/overview.slint` does with `columns` and `index / columns`.
- An element under an `if` has an id that is visible only inside the `if`; reading it from outside is `Cannot access id`. Read it from inside the `if`, or keep the element and use `visible`.

### Measuring and binding loops

An element that is not a layout takes its minimum and maximum size from every child without an `x` or `y`, invisible ones too. A `Text { opacity: 0; }` kept only to read its `preferred-width` holds its parent at least that wide, and a wrapper with `width: 0` does not stop it. Give the measuring element `x: 0;`: it then counts for nothing around it, and its `preferred-width` stays right ([`measure-while-hidden`](lints.md#measure-while-hidden)).

A size that reads a position or size the layout itself produces is a binding loop: a `width` that reads a sibling's `x`, or an `Image` whose `source` reads `root.width` in a window the image sizes. `atria check` reports it, as an error where the loop runs through properties and as a warning where it runs through an element's size. Read `Screen.width` for the output's size (`examples/features/wallpaper/shell.slint`), or give the element an `x` or `y`.


### Equal columns

Equal columns in a `HorizontalLayout` need `min-width` as well. `preferred-width: 0px` with the same `horizontal-stretch` on each cell is not enough: a cell's minimum still comes from its text, and the space left over is shared on top of it, so a long label gets a wider column. `min-width: 0px` takes the text out ([`examples/noctria/panels/calendar.slint`](../../examples/noctria/panels/calendar.slint)), or a fixed `min-width` and `preferred-width` sets the column ([`examples/gnotria/date-menu.slint`](../../examples/gnotria/date-menu.slint)).

### A global cannot animate

A global cannot `animate` (`A global component cannot have animations`), so a change of palette cannot cross-fade by itself. The global holds the two palettes and a `fade` from 0 to 1, and a small element in each window animates `fade` ([`ThemeFade`](../../examples/noctria/widgets/base.slint)).

### Animations inside `states`

Inside a `states` entry the animation goes in `in { }` or `out { }`, and it may name only properties that state sets. Naming another is an error (`The property is not changed as part of this transition`); there is no separate `transitions` block:

```slint
import { LayerWindow } from "@atria/lib.slint";

export component Card inherits LayerWindow {
    namespace: "card";
    in property <bool> open;

    frame := Rectangle {
        width: 40px;
        height: 40px;
        background: red;
        states [
            shown when root.open: {
                frame.opacity: 1;
                in { animate frame.opacity { duration: 150ms; } }
            }
            hidden when !root.open: {
                frame.opacity: 0;
                in { animate frame.opacity { duration: 150ms; } }
            }
        ]
    }
}
```

### `accessible-role: text`

A component that declares `in property <string> text` cannot also write `accessible-role: text;`: the name `text` is read as the property, and Slint says `Cannot convert string to AccessibleRole`. Write `AccessibleRole.text`:

```slint
import { LayerWindow } from "@atria/lib.slint";

component Note inherits Rectangle {
    in property <string> text;

    accessible-role: AccessibleRole.text;
    accessible-label: root.text;
}

export component Bar inherits LayerWindow {
    namespace: "bar";

    Note { width: 40px; height: 20px; text: "hello"; }
}
```
