#!/usr/bin/env bash
# Rewrites the generated files from their sources: each service crate's library file, the
# reference pages of the library, the command line and the lints, and the crate diagram in
# docs/architecture.md. It runs cargo only.
#
# With --options it also rewrites the Nix option pages through a nix build (only Nix can evaluate
# the modules); run that part when a module option changed.
set -euo pipefail
cd "$(dirname "$0")/.."

options=false
case "${1:-}" in
    "") ;;
    --options) options=true ;;
    *) echo "usage: $0 [--options]" >&2; exit 2 ;;
esac

export ATRIA_TEST_BLESS=1

# the service crates' files in ui/; the filter matches the one test each crate has
cargo test --locked --workspace -- the_generated_file
# the library pages first, then the command line and lints pages, whose test is in the binary
cargo test --locked -p atria --lib -- --ignored reference::tests::the_committed
cargo test --locked -p atria --bin atria -- --ignored docs::tests::the_committed
# the crate diagram
cargo test --locked -p atria --test reference -- --ignored the_crate_diagram

if $options; then
    out=$(nix build .#options-doc --no-link --print-out-paths)
    install -m 644 "$out"/*.md docs/guide/reference/
fi
