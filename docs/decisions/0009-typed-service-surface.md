# 0009. A global's surface is typed Rust, mapped to Slint by generated tables

Status: accepted

## Context

A global's data shape would otherwise be written several times: the parse, the internal types, the public state, the mapping to Slint values, and the Slint struct. Each copy drifts.

## Decision

- A service writes Rust types and derives the rest, in `atria-macros` with the traits in `atria-core`:
  - `Shape` for structs and enums that cross to a config;
  - `View` for a global's properties, projected from the service's state, with the availability pair, keyed lists, rate-driven and watched fields, and activity-filled fields;
  - `Action` for an action and its Slint callback;
  - `Query` for an ask with arguments and its answer type;
  - `Activity` for an element a window places;
  - `Event` for a handler a window declares.
- Plain values cross the thread boundary: answers, actions and demand are data, with no Slint types.
- The Slint file of each global is generated from these types, carries their doc comments, and is committed. A test fails when the committed copy is stale and compiles it with the pinned compiler; `ATRIA_TEST_BLESS=1` regenerates it.
- The runtime has one generic path for every global, driven by the service's definition and the generated tables (element to global, event to global, global to service); it names no service.

## Consequences

- A field is declared once, with its documentation, and appears in the library, the reference and the config checks.
- A service crate never names Slint or the interpreter, so the API outlives the interpreter.
- Doc comments on everything a config author reads are required, because the generated file carries them.
- A name clash between generated elements, events or asks is a compile-time error of the generator.

## Alternatives considered

- A hand-written binding per global: five copies of every shape, and a sixth in each fake.

See [services](../development/services.md).
