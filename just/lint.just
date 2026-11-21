# The lints: `just lint` runs them all, `just lint SCOPE` one.

set working-directory := '..'

# every lint below
[default]
all: fmt rust cli rustdoc shell examples docs

# the formatting, as CI checks it (`just fmt` formats)
fmt:
    cargo fmt --all -- --check

# clippy with warnings as errors
rust:
    cargo clippy --locked --workspace --all-targets -- -D warnings

# the runtime builds without its command line
cli:
    cargo check --locked -p atria --no-default-features --lib

# rustdoc with warnings as errors
rustdoc:
    RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps

# the scripts in tools/ and contrib/
shell:
    shellcheck --shell=bash tools/*.sh
    shellcheck --shell=sh contrib/gnupg/pinentry-atria-fallback contrib/greeter/atria-greeter contrib/greeter/atria-greeter-in-compositor

# every example and test config, warnings as errors
examples:
    cargo build --locked -q -p atria --bin atria
    for dir in $(find examples tests/e2e-shell -name shell.slint -not -path '*/custom-service/*' | xargs -n1 dirname | sort -u); do \
        target/debug/atria check --deny-warnings --config "$dir" || exit 1; \
    done

# one config, warnings as errors
config path:
    cargo run -q -p atria -- check --deny-warnings --config {{ path }}

# the docs: links, anchors, size budgets, and the generated pages and lint names against the code
docs:
    python3 -I tools/check-docs.py
    python3 -I tools/test-check-docs.py
    cargo test --locked -p atria --lib --bins --test reference -- --ignored the_committed the_crate_diagram the_environment_page the_guide_and_the_reference
    cargo test --locked -p atria-ipc --lib -- --ignored the_reference_page
