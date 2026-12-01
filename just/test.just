# The tests: `just test` runs the unit, service and UI tests, `just test SCOPE` another kind.

set working-directory := '..'

# the tray's libappindicator test needs a helper only the Nix build provides
skip_tray := if env("ATRIA_TEST_TRAY_INDICATOR", "") == "" { "--skip a_libappindicator" } else { "" }

# the unit, service and UI tests; end-to-end tests stay ignored
[default]
unit *args:
    cargo test --locked --workspace {{ args }}

# the end-to-end suites in a pool of headless sessions (filters, `--suite`, `--sessions N`, …)
e2e *args:
    cargo run -q -p atria-e2e-runner -- {{ skip_tray }} {{ args }}

# the Hyprland end-to-end tests, in Hyprland sessions
hyprland *args:
    cargo run -q -p atria-e2e-runner -- --compositor hyprland --sessions 2 --suite atria:e2e hyprland {{ args }}

# the niri end-to-end tests, in niri sessions
niri *args:
    cargo run -q -p atria-e2e-runner -- --compositor niri --sessions 2 --suite atria:e2e niri {{ args }}

# the stability gate for some tests: repeated, under load, a flaky run fails it
gate +tests:
    cargo run -q -p atria-e2e-runner -- --repeat 20 --load 8 --strict {{ tests }}

# some tests one by one in one session you can watch (it prints the viewer command); a failure waits for Enter
watch +tests:
    cargo run -q -p atria-e2e-runner -- --watch {{ tests }}

# the benchmark: startup, idle cost, memory and interaction latency in its own session
bench *args:
    cargo run -q -p atria-headless -- bench {{ args }}
