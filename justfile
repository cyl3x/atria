# The commands for working on atria. `just` lists them; `just lint`, `just test` and `just update`
# take a scope (`just lint docs`). The dev shell (`nix develop`) has every tool they need, and
# docs/testing.md says what each check covers.

mod lint 'just/lint.just'
mod test 'just/test.just'
mod update 'just/update.just'

[default]
_list:
    @just --list --list-submodules --unsorted

# type-check every crate and target
check:
    cargo check --workspace --all-targets

# build the shell and the headless session's helpers
build:
    cargo build -p atria -p atria-headless -p atria-headless-fakes -p atria-headless-input

# run the shell with a config on your own session (`just headless` keeps it off your desktop)
run config *args:
    cargo run -p atria -- --config {{ config }} {{ args }}

# format every crate
fmt:
    cargo fmt --all

# a private headless session: start, stop, run, fakes, input, shot, … (`just headless --help`)
headless *args:
    cargo run -q -p atria-headless -- {{ args }}

# what CI checks, without Nix: every lint and the unit tests
ci:
    just lint
    just test

# every Nix check: fmt, clippy, tests, the package, the modules and the VM tests
flake:
    nix flake check
