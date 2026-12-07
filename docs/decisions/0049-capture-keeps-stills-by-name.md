# 0049. Capture keeps stills by name, taken one at a time in numbered captures

Status: accepted (amends [0026](0026-capture-one-job.md))

## Context

[0026](0026-capture-one-job.md) keeps one still. A config that freezes every output at once, or takes a screenshot while a drawing freeze shows, needs several: with one, the second capture replaces the first from under the window that shows it, and one `capturing` slot ends one output's attempt with another's result.

## Decision

- **A still has a name the config picks.** `capture(name, target)` takes the target's still under `name` and replaces that name's earlier still once the new one is in. `still(name)` is a query answered with the picture, empty until the still exists. `save`, `save-region`, `copy`, `copy-region` and `discard` name their still; a name without one fails `not-ready`. A region is in the still's pixels, whose size is `still(name).width` and `.height`.
- **Captures are numbered.** Each call has a number, as saves and copies have, and the capture's end reaches the attempt of its own call. `capture-attempt` stays the latest call's.
- **One capture at a time,** through the one pool of 0026, in the order of the calls. A new capture of a name replaces that name's queued capture, which ends `failed`; the captures of other names queue behind it.
- **The live sample has a slot and a pool of its own.** `sample` and `sample-color` follow a point of an output through `wlr-screencopy` region frames, while a counting window reads them. A copy that waits for damage there would hold up the stills and the previews, so the sample's frame, buffer and pool are beside the job and have no deadline. One frame is in flight: an immediate copy runs to its end and the next one asks for the latest point, an unchanged point copies with damage, and only a frame waiting for damage is replaced by a move. Pixels equal to the last ones update nothing; otherwise the magnifier's own redraw is damage that captures again.
- **A still is kept** from its capture until `discard(name)`, or until a counting window asked for `still(name)` and none does any more. A hold keeps it through a save after its window hides.

## Consequences

- Memory is 4 bytes a pixel of each kept still's source, held twice while shown, besides one frame in the pool and the previews; this replaces 0026's "one frame plus the previews". A freeze of every output costs the sum of the outputs.
- A name is the config's to keep apart: two features that pick one name share its still.
- Damage anywhere on the output completes a frame, not damage in the box (`wlr-screencopy` as wlroots 0.20 implements it), so a clock elsewhere on the output costs one small frame per tick while the sample is read. A compositor with only `ext-image-copy-capture` has no sample: it has no region, and a frame of 3840 by 2160 is 33 MB.
- A still is answered like a preview, so a window that doesn't ask for it holds nothing.
