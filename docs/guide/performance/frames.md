# Frames and animations

While anything in a window moves, the window draws every frame (the GPU renderer all of it, the software renderer the changed region), and every binding whose inputs changed runs again. A window that animates one element pays for the rest of it too. `msg stats` counts each window's frames: a window that draws while nothing on it visibly moves is the place to start ([find what costs](../how-to/find-what-costs.md#a-window-that-keeps-drawing)).

## Animations

- **A binding that reads `animation-tick()` runs whole on every frame.** Move what doesn't change into a property of its own, which runs once: a raindrop's random offset, a `sin` of constants. In a wallpaper of 80 raindrops this took the frame from 0.9-1.1 ms to 0.65-0.78 ms and 32 G to 23-26 G instructions per 20 s. [`call-per-frame`](../lints.md#call-per-frame) finds the calls.
- **A `Timer` that moves something marks the window changed on every tick,** also while what it moves rests. Step at the rate the motion needs, every 60 ms for a scrolling title, not every frame; and stop the timer for the rests. `Marquee` does this for a scrolling title ([reference](../reference/library/Marquee.md)). A title that scrolled every frame drew 908 frames in 15 s against 26 with the scroll off (1.9 s of CPU a minute against 0.9 s once stepped at 60 ms); its 60 ms timer through the rests still drew 344 frames per 20 s, three quarters of them for nothing, and 127 once the timer waited out each rest. A property that is set draws a frame whether or not its value changed visibly: step a state machine, not a clock.
- **Cache what stays still next to what moves.** With the GPU renderer, `cache-rendering-hint: true` draws an element and its children once into a layer and reuses it until they change. A bar of 1 150 items redrew all of them for each step of one title: its static rows as layers took 2.16 G to 0.79 G instructions per 20 s. A dashboard's cards as layers took 7.2 G to 4.7 G for the open dashboard, and the bar as one layer another 18 %. One layer per group, not per item: four row layers cost 0.72 G where a layer per pill cost 1.11 G.
- **Layers that move together are one picture.** Four wave layers with one speed and one phase, drawn as eight images, became one pre-composed image: 26.0 G to 23.4 G.
- **Leave the hint off what changes size every frame.** Its layer is allocated again each frame, which costs more than drawing it: a panel outline with the hint on always took 20 MB of GPU memory more and was slower; on only while it rests, it saved 9 %.
- **A cached layer sits on a whole pixel,** so an edge can move by up to one pixel, and a rotated layer is sampled, which softens edges. Compare before keeping a hint on text.
- **The software renderer ignores the hint.**

## Rotated or scaled text

Text under `transform-rotation` or `transform-scale` is tessellated again every frame (and the software renderer doesn't draw the transform at all: [`transform-not-drawn`](../lints.md#transform-not-drawn)). Two 30 px glyphs in a rotated capsule were 0.45 ms of its 0.69 ms frame; with `cache-rendering-hint: true` the frame took 0.27 ms ([`text-transform-uncached`](../lints.md#text-transform-uncached) finds them). A row of text that scrolls as a whole is the same: put both copies in one cached rectangle and move the rectangle's `x`, and the glyphs are laid out once: 0.27 ms to 0.09 ms.

## Opacity and clip nesting

Each level of `opacity` or `clip` nesting adds a render pass, so nested ones multiply. Fade the one element that fades, and do not wrap a panel in several clipping rectangles for rounded corners when the frame already rounds.

## Animated sizes

Animate `x`, `y`, `opacity` and colours. Animating `width` or `height` runs the layout on every frame ([`size-animated`](../lints.md#size-animated)).

## Transparent pictures

A picture costs its full size, transparent pixels included, as pixels and again as a texture. A 3840 × 2194 picture that was opaque in one band and two columns, cut into those pieces (1.1 M pixels instead of 8.4 M) and laid out where they were, saved about 60 MB of memory and 36 MB of GPU memory. Crop a picture that is mostly transparent to its opaque parts; [images](lists-and-memory.md#images-and-icons) has the size to request.

## The renderer

Windows draw with the software renderer: a shell redraws small regions, which it rasterises without a GPU context, driver threads or GPU memory per window. On a full shell config that is about 60 MB less memory and half the CPU, with better frame tails ([decision 0044](../../decisions/0044-software-renderer-by-default.md)). `--renderer gpu` (or `ATRIA_RENDERER=gpu`) opts into the GPU renderer. Compare the frame times in `msg stats` before and after.

The GPU renderer pays where:

- a surface is redrawn whole every frame at a high resolution, such as a lock screen's fade at 4K (about 15 ms a frame in software, at the budget of 60 Hz);
- an element needs `transform-rotation` or `transform-scale`, which the software renderer leaves untransformed;
- `cache-rendering-hint` has layers to keep, which the software renderer ignores.

It costs memory: about 20 MB of GPU memory at rest and 65 MB in use on a full config, 150 MB in a config with a full-screen animation.
