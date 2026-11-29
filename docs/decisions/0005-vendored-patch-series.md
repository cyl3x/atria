# 0005. Patched dependencies are vendored as a per-crate patch series, written so they could go upstream

Status: accepted

## Context

Some behaviour needs a change in Slint or femtovg: the interpreter's retained compiler state, a shared set of GL programs, the list of a definition's referenced globals, a few hooks. Cargo has no patch-file support: `[patch]` replaces a source with a path or a git repository. Carrying changes must be cheap, because every Slint upgrade touches them.

## Decision

- `vendor/patches/<crate>/NNNN-<slug>.patch` is the source: one `git format-patch` file per change, for `slint-interpreter`, `i-slint-compiler`, `i-slint-core`, `i-slint-renderer-femtovg`, `i-slint-renderer-software`, `nonstick` and `femtovg`. A patch's message is the whole proposal (problem, change, measurements, risks).
- `vendor/<crate>/` is generated and not committed. `vendor/crates.toml` pins each crate's version and the sha256 of its `.crate`; `tools/vendor.sh refresh` downloads once into a cache, verifies, strips tests and examples, applies the series and stamps the result with its inputs. Cargo reaches it through `[patch.crates-io]`. A build whose directory is older than the series or the pin fails and names `tools/vendor.sh refresh`.
- Nix fetches the `.crate` files by hash and runs the same script offline, so builds stay offline.
- `tools/vendor.sh` also has `edit`, `export`, `upgrade` (a `git rebase --onto` of the series onto a new release, with rerere, dropping a change a release already contains), `drop`, `try` and `probe`, which reports when a series stops rebasing onto the newest release.
- Every change is written so it can be proposed upstream, and a vendored crate is removed as soon as a release contains its changes. Slint is upgraded at a minor release, and only when something needed lands; femtovg only when Slint's requirement moves.

## Consequences

- Changes are reviewed as patches, not as a fork.
- The shared GL programs have a risk: the cache is thread-local and never freed, and a share group id must not be reused while any context in it exists.
- Because `[patch]` does not reach a dependent crate, the Rust crates cannot be published ([0006](0006-public-interface-promise.md)).
- A clone needs `tools/vendor.sh refresh` before the first build.

## Alternatives considered

- A fork through `[patch]` to a git repository: a second repository and the network at build time.
- One regenerated diff per crate: upgrades fail on hunks that cannot be placed.

See [development](../README.md).
