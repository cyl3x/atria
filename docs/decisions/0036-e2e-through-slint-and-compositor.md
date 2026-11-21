# 0036. End-to-end tests see through Slint over IPC and act through the compositor

Status: accepted

## Context

A test of a shell has to find what is on screen and act as a user would. Pixels are fragile for finding things; synthetic events that skip the platform hide focus, input region and scale bugs.

## Decision

- **See through Slint.** A shell started with `ATRIA_TEST_MODE=1` answers element queries on its IPC socket (`msg elements`), using Slint's own element search: by `accessible-id`, label or role, with value, state and geometry. Without the variable the requests are refused, so a user's session never answers them. Hooks are `accessible-id`s, like Playwright's test ids.
- **Act through the compositor.** A test sends keys and clicks through the headless session's virtual keyboard and pointer, so focus, input regions, surface placement and scale stay the compositor's. A Wayland client never learns where its layer surface sits, so a test moves the pointer to an estimated point and reads back where the window felt it: `msg stats` reports the pointer's surface-local position per window.
- **`activate` and `tap`** are for what real input cannot reach: the element's accessible default action, and a touch at a point (a headless compositor has no touch device). Their names show that the test skips part of the stack. `activate` needs exactly one match.
- **Latency.** Each window reports its first and last committed frame, so a test measures an action against its own clock. The stamp is taken where either renderer commits.
- **Events.** In test mode the shell also records typed events (`tracing` events with the target `atria_test`, kept in a bounded ring, read by `msg test-events`), so a test waits on a fact instead of counting log text.
- The kit (`atria-e2e`) polls every wait and fails with what it expected and what it last saw. It has no fixed sleeps. A failed test keeps its screenshot, stats, elements, action log and the shell's log.

## Consequences

- Tests read like a user's steps and stay valid across restyling.
- A shell that ends before its test does fails the test: a crash never reads as an element that is gone.
- The test-only requests are not part of the promised interface ([0006](0006-public-interface-promise.md)).

See [testing](../testing.md).
