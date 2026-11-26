#!/usr/bin/env bash
# Checks that the vendored crates can be generated (docs/decisions/0005-vendored-patch-series.md): every series applies to the
# pinned registry source, and vendor/<crate>/ is fresh. With --upstream (needs the network) the checksums in
# vendor/crates.toml are the ones crates.io publishes.
set -euo pipefail
cd "$(dirname "$0")/.."

tools/vendor.sh refresh
[ "${1:-}" = "--upstream" ] && tools/vendor.sh verify
exit 0
