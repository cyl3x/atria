# Appear

A component of the `@atria` library, declared in `window.slint`.

Turns `appeared` true after the first frame that drew it, so a new element fades in without a
`Timer`: `opacity: appear.appeared ? 1 : 0; animate opacity { duration: 200ms; }` next to
`appear := Appear { }`. Slint animates a property only from a value it has drawn, and an
element's first drawing never animates: the element's first frame shows `appeared` false, and
the change to true after it is what animates.

Use it for the fade-in of a row a `for` adds (a popup in a list), and of a window's content on
its first visible frame. A window that is hidden while the element is created draws it, and so
turns `appeared`, after the window's first frame once shown. Nothing redraws while `appeared`
is settled: it is assigned once, not bound to a counter.

It has no size: put it outside layouts, or it takes a slot and the layout's spacing.

```slint
import { Appear } from "@atria/lib.slint";
```

## Properties

| Name | Direction | Type | Description |
|---|---|---|---|
| `appeared` | `out` | `bool` | False in the frame that first draws the element, true afterwards. |
