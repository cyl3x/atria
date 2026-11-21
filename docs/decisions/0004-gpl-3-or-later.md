# 0004. The project is GPL-3.0-or-later

Status: accepted

## Context

atria builds on Slint, which is offered under GPL-3.0 or under a royalty-free licence with attribution terms, a commercial one, and others.

## Decision

The project is licensed GPL-3.0-or-later (`license` in the workspace manifest, and the `LICENSE` file).

## Consequences

- It is compatible with Slint's GPL-3.0 option, without the attribution terms of its royalty-free licence.
- A shell that links atria as a library and is distributed must be GPL-compatible.
- The patch series that modify vendored crates ([0005](0005-vendored-patch-series.md)) are the notice of modification, and each vendored crate keeps its licence files.
