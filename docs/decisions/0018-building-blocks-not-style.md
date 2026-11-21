# 0018. The library offers building blocks that carry behaviour, not a style; script services stand in for Rust

Status: accepted

## Context

A style is the shell's choice, and everything styled can be written in Slint by the config. What a `.slint` file cannot do alone is windows, service globals, computing functions and the runtime's plumbing, and behaviour that is boilerplate in every config: change events, timers, sliders, focus, keyboard navigation.

## Decision

- The library has no theme, tokens or styled widgets. It offers what draws nothing or little: windows, service globals, `ClickArea`, `SliderArea`, `SecretField`, change events and `hide-after` for an OSD, focus on show, key navigation, richer `Lists` queries. A config draws them as it likes.
- A styled kit is a widget pack: a library of Slint files a config imports.
- `settings.toml` fills the config's own globals, with nothing reserved for a theme ([0021](0021-settings-toml-fills-globals.md)).
- Discoverability counts as API: examples and guides show the shortest form first.
- A service that does not need Rust is a script service: a global the config declares with `out property <[string]> script`, filled by a program's JSON lines. It follows the rules of every service: it runs while a counting window reads, asks or calls it, and stops otherwise. `Sources` runs commands and reads files the same way.

## Consequences

- The library does not date and does not clash with a config's look.
- A behaviour that three configs would each write belongs in the library; taste does not.
- Complex services remain Rust crates ([0008](0008-actor-service-model.md)); script services are for small ones.

## Alternatives considered

- A themed widget kit with an extended token set: Slint's own libraries show that tokens only theme that library's widgets.
- Slint's std-widgets as the base: they cannot take outside tokens.

See [script services](../guide/script-services.md) and [library conventions](../development/library-conventions.md).
