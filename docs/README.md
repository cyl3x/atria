# Documentation

atria is a desktop shell framework: a runtime that loads a shell config written in Slint and backs it with services over D-Bus, PipeWire, udev and compositor IPC, on its own Wayland layer-shell backend.

## Writing a config

- [Getting started](guide/getting-started.md): a first config, running it, checking it. Start here; the full shells `examples/{gnotria,cytria,noctria}/` show what a config can be.
- [Concepts](guide/concepts.md): how a config talks to services, and why a service runs.
- [Guide](guide/README.md): the tutorial, the how-tos and the generated reference.

## Changing atria

- [Working on atria](guidelines/behavior.md): how to approach a change. Start here, then [testing](testing.md); `just` lists the commands, and `nix develop` has the tools.
- [Coding guidelines](guidelines/coding.md): the Rust and Slint rules.
- [Documentation guidelines](guidelines/documentation.md): the four kinds of page, and how each is written.
- [Architecture](architecture.md): the threads, crates, bridge, backend, IPC and startup.
- [Writing a service](development/services.md): the author's guide, with `crates/services/clock` and `examples/custom-service` beside it.
- [Library conventions](development/library-conventions.md): naming and shape of every global.
- [The Wayland platform](development/wayland-platform.md): windows, input and rendering (`atria-wayland`).
- [Testing](testing.md): the test layers, the headless session, the end-to-end kit.
- [Performance](performance.md): the budgets, the benchmark and its gates; read it before a claim about speed or memory.
- [Decisions](decisions.md): why the larger choices are what they are.
