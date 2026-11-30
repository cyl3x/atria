# Migration

The breaking changes of each release, newest first, and the edit each needs; everything else is in the release notes. Until 1.0 a change to the public interface lands without a transition period ([ADR 0006](docs/decisions/0006-public-interface-promise.md)); `atria check` points at every line that no longer compiles.

## Unreleased

### `pointer-regions` became `InputRegion`

`LayerWindow.pointer-regions` and the `PointerRegion` struct are gone. Put an `InputRegion` into each element that takes the pointer; `pointer-input: PointerInput.regions` keeps its meaning, the window takes the pointer only there.

```slint
// fragment: before
pointer-input: PointerInput.regions;
pointer-regions: [{ x: panel.x, y: panel.y, width: panel.width, height: panel.height }];
panel := Rectangle { /* … */ }
```

```slint
// fragment: after
pointer-input: PointerInput.regions;
panel := Rectangle {
    InputRegion { width: parent.width; height: parent.height; }
    /* … */
}
```

The region follows the element wherever it is, so offsets you computed by hand for a nested or moving element go.
