# `Lists`

Slint bindings cannot count, filter or sort a list. `Lists` does it for any list a library global publishes (`Toplevels.toplevels`, `Audio.devices`, `Notifications.notifications`, ...), so services publish no counts or filtered copies. Every `Lists` callback is pure: call it in a binding.

```slint
import { Lists, LayerWindow } from "@atria/lib.slint";
import { Toplevels } from "@atria/toplevels.slint";

export component Bar inherits LayerWindow {
    namespace: "bar";

    VerticalLayout {
        Text {
            text: "minimized windows: "
                + Lists.count-toplevel(Toplevels.toplevels, [Lists.equals("minimized", "true")]);
        }
        // answers are indices; the rows stay where they are
        for index in Lists.filter-toplevel(Toplevels.toplevels, [Lists.equals("minimized", "true")]): Text {
            text: Toplevels.toplevels[index].title;
        }
    }
}
```

## The callbacks of a row type

Each row type has six callbacks, named after the row type in kebab case (`CompositorWindow` is `compositor-window`):

| Callback | Answers |
|---|---|
| `count-T(items, conditions)` | how many rows meet the conditions |
| `filter-T(items, conditions)` | the indices of those rows |
| `find-T(items, conditions)` | the index of the first, `-1` when none |
| `sort-T(items, conditions, field, descending)` | the indices of those rows, ordered by a field |
| `distinct-T(items, conditions, field)` | the values of a field once each, as `[string]` |
| `aggregate-T(items, conditions, field, kind)` | `ListAggregate.min`, `max` or `sum` of a number field, `0` when nothing matches |

A config gets the callbacks of the row types of the library files whose names it imports: importing `Audio` and `Lists` gives `count-audio-device` and nothing for the compositor, so a config pays only for the lists it can reach. [`Lists`](reference/library/Lists.md) has every callback, and [library conventions](../development/library-conventions.md) the rules for order and stability. A `for` over a result keeps the components of the rows that remain.

## Conditions

The conditions are a list that every row must meet, each written as a field name and a value as text (`"\{x}"` for a number): `Lists.equals`, `differs`, `less`, `at-most`, `greater` and `at-least`.

- `Lists.one-of(field, ["a", "b"])` holds when the field equals any of the values, and `Lists.none-of` when it equals none.
- `Lists.matches(field, "^pattern$")` holds when the field's text matches the regular expression. A pattern that does not compile matches nothing, and the shell logs it once.
- `Lists.contains(field, "text")` holds when the text contains it, whatever the case.
- `Lists.contains-words(field, "two words")` holds when the text contains every word, split on whitespace, in any order and whatever the case; no words holds for every row that has the field. Case is folded as `contains` folds it, by Unicode lowercase.
- Conditions are joined by "and". Wrap those that should be joined by "or" in `Lists.either(group, condition)` with the same nonzero group number. Each group needs one of its conditions to hold, and several groups, with the plain conditions, all must.

A field name a row does not have never matches. `atria check` warns about a literal one ([`list-field-unknown`](lints.md#list-field-unknown)), and the running shell logs a name built at run time once. When a filter finds nothing, check the spelling in the row's reference page.

```slint
import { LayerWindow, ListAggregate, Lists } from "@atria/lib.slint";
import { Bluetooth } from "@atria/bluetooth.slint";
import { Compositor } from "@atria/compositor.slint";
import { Toplevels } from "@atria/toplevels.slint";

export component Status inherits LayerWindow {
    namespace: "status";

    // paired or bonded, and not a mouse
    property <int> known: Lists.count-bluetooth-device(Bluetooth.devices, [
        Lists.either(1, Lists.equals("paired", "true")),
        Lists.either(1, Lists.equals("bonded", "true")),
        Lists.differs("kind", "mouse"),
    ]);
    property <int> terminals: Lists.count-toplevel(Toplevels.toplevels, [Lists.matches("app-id", "^(foot|alacritty)$")]);
    property <int> browser-tabs: Lists.count-toplevel(Toplevels.toplevels, [Lists.contains("title", "firefox")]);
    // the widest window: 0 when nothing matches or the field is not a number
    property <float> widest: Lists.aggregate-compositor-window(Compositor.windows, [], "width", ListAggregate.max);
    // the next layout after the current one, wrapping around
    property <[string]> layouts: ["us", "de", "fr"];
    in-out property <string> layout: "us";
    property <string> next-layout: layouts[Math.mod(Lists.index-of(layouts, layout) + 1, layouts.length)];
}
```

## Lists of strings

`Lists.with(items, value)` and `Lists.without(items, value)` edit a list of strings: the list with `value` added at the end when it is not in it, and without any occurrence of it. A callback cannot change a list in place, so write the result back: `Saved.pins = Lists.with(Saved.pins, app-id);` pins an application and `Saved.pins = Lists.without(Saved.pins, app-id);` unpins it, and `Saved` keeps the list across restarts ([`examples/features/lists`](../../examples/features/lists/shell.slint) is the example).

`Lists.index-of(items, value)` is the index of a string in a `[string]`, and `-1` when it is not there. `Lists.sorted(items)` is a `[string]` in byte order. `Lists.sorted(Lists.distinct-T(…))` is a field's values once each in a stable order, where `distinct-T` alone follows the rows.

[`examples/features/lists`](../../examples/features/lists/shell.slint) uses all of them on `Compositor.windows`.
