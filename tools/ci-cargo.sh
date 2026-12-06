#!/usr/bin/env bash
# The pull requests' cargo checks (.github/workflows/ci.yml), in `nix develop .#ci`, on a target restored from `main`'s run:
#   tools/ci-cargo.sh <step>...    steps: clippy | tests | e2e | docs | docs-tests | warm
# Several steps run in order on one build: `tests e2e` compiles the test binaries once.
# `warm` is `main`'s run, which builds all four's artefacts for the cache. A step reads the same code as the Nix check of its name.
set -euo pipefail
cd "$(dirname "$0")/.."

profile=release-quick
target=$(realpath -m "${CARGO_TARGET_DIR:-target}")
stamp=$target/.ci-commit

# cargo rebuilds a path crate when a source is newer than its artefact, and a checkout makes every file new (a build script may watch a directory, so those too). Files the cached target's
# commit and HEAD share get an old time; the ones that differ, and the vendored crates when their series changed, get now.
settle_times() {
    local base=""
    if [ -f "$stamp" ]; then base=$(<"$stamp"); fi
    if [ -z "$base" ] || ! git cat-file -e "$base^{commit}" 2>/dev/null; then
        echo "no cached target to settle against"
        return
    fi
    find "$PWD" \( -path "$PWD/.git" -o -path "$target" \) -prune -o \( -type f -o -type d \) -exec touch -h -d '2000-01-01 00:00:00' {} +
    git diff --name-only -z "$base" HEAD | xargs -0 -r touch -h -c
    if ! git diff --quiet "$base" HEAD -- vendor/patches vendor/crates.toml; then
        find vendor \( -type f -o -type d \) -exec touch -h {} +
    fi
}

prepare() {
    tools/vendor.sh refresh
    settle_times
}

clippy() {
    cargo clippy --locked --workspace --all-targets --profile "$profile" -- --deny warnings
}

tests() {
    cargo test --locked --workspace --profile "$profile"
}

# the tests that compare the docs with the code; the Nix `docs` check runs this step too, so the two can't differ
docs_tests() {
    cargo test --locked --profile "$profile" -p atria --lib --bins --test reference -- --ignored the_committed the_crate_diagram the_environment_page the_guide_and_the_reference the_guide_samples
    cargo test --locked --profile "$profile" -p atria-ipc --lib -- --ignored the_reference_page
}

# and the guide's snippets through the built binary
docs() {
    docs_tests
    python3 -I tools/check-docs.py --atria "$target/$profile/atria"
}

# the Nix `e2e` check: the test binaries and the runner built once, the runner running them in a pool of headless sessions
e2e() {
    local work evidence sessions runner
    # the sessions' sockets live under it, and a socket's path has at most 107 bytes
    work=$(mktemp -d /tmp/e2e.XXXXXX)
    evidence=${E2E_EVIDENCE:-$work/e2e-evidence}
    cargo test --locked --workspace --no-run --profile "$profile" --message-format=json \
        | jq -r 'select(.reason == "compiler-artifact" and .profile.test and .target.kind == ["test"])
            | [(.package_id | if test("#.*@") then sub(".*#"; "") | sub("@.*"; "") else sub("#.*"; "") | sub(".*/"; "") end), .target.name, .executable, (.manifest_path | sub("/Cargo.toml$"; ""))]
            | @tsv' > "$work/e2e-bins.tsv"
    wc -l "$work/e2e-bins.tsv"
    runner=$(cargo build --locked --profile "$profile" -p atria-e2e-runner --message-format=json \
        | jq -r 'select(.reason == "compiler-artifact" and .target.name == "e2e-run") | .executable')
    # the session's tools the Nix check takes from sessionTools
    cargo build --locked --profile "$profile" -p atria-headless-fakes -p atria-headless-input
    export PATH=$target/$profile:$PATH
    export HOME=$work/home XDG_RUNTIME_DIR=$work/runtime
    mkdir -p "$HOME"
    mkdir -m 700 "$XDG_RUNTIME_DIR"
    # a session renders in software and uses two cores, at most four sessions
    sessions=$(( $(nproc) / 2 ))
    if [ "$sessions" -lt 1 ]; then sessions=1; fi
    if [ "$sessions" -gt 4 ]; then sessions=4; fi
    "$runner" --bins "$work/e2e-bins.tsv" --sessions "$sessions" \
        --artefacts "$evidence" --report "$work/e2e-report.json" \
        || { status=$?; cp "$work/e2e-report.json" "$evidence/" 2>/dev/null || true; exit "$status"; }
}

# everything the four steps build, for `main` to cache
warm() {
    clippy
    cargo test --locked --workspace --no-run --profile "$profile"
    cargo build --locked --profile "$profile" -p atria-e2e-runner -p atria-headless-fakes -p atria-headless-input
    # the docs step builds these packages alone, with the features they need on their own
    cargo test --locked --profile "$profile" --no-run -p atria --lib --bins --test reference
    cargo test --locked --profile "$profile" --no-run -p atria-ipc --lib
    git rev-parse HEAD > "$stamp"
}

usage() { echo "usage: $0 clippy|tests|e2e|docs|warm... | docs-tests" >&2; exit 2; }
[ $# -gt 0 ] || usage
if [ "$1" = docs-tests ]; then docs_tests; exit; fi
for step in "$@"; do
    case $step in clippy | tests | e2e | docs | warm) ;; *) usage ;; esac
done
prepare
for step in "$@"; do "$step"; done
