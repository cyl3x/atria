//! The window rules.

use super::view::{Config, Literal, Showing, WindowKind};
use super::{Group, Renderers, Rule, Sink};

pub(crate) const SHOWN_WHILE_STARTS_SHOWN: Rule = Rule {
    name: "shown-while-starts-shown",
    group: Group::Windows,
    summary: "`shown-while` on a window that starts shown does nothing.",
    renderers: Renderers::Both,
    run: shown_while_starts_shown,
};

/// A `shown-while` bound by a window that starts shown, in its own body, through a two-way
/// binding, or in a base the config declares.
fn shown_while_starts_shown(config: &Config<'_>, out: &mut Sink<'_>) {
    for window in config
        .windows
        .iter()
        .filter(|window| window.showing == Showing::Always)
    {
        let Some(binding) = config.window_binding(window, "shown-while") else {
            continue;
        };
        let name = config.window_name(window);
        out.warning(
            binding.at,
            format!("`shown-while` does nothing on window `{name}`, which starts shown"),
        )
        .note("the runtime follows `shown-while` only for a window that starts hidden")
        .help("add `starts-hidden: true;` to the window");
    }
}

pub(crate) const SHOWN_WHILE_READS_WATCHED: Rule = Rule {
    name: "shown-while-reads-watched",
    group: Group::Windows,
    summary: "`shown-while` built on a watched or rate-driven property cannot change while the window is hidden.",
    renderers: Renderers::Both,
    run: shown_while_reads_watched,
};

/// A `shown-while` of a window that starts hidden, reading a watched or rate-driven property
/// that no `Logic` window reads: the hidden window doesn't count, so the property is not kept
/// current and the condition cannot change.
fn shown_while_reads_watched(config: &Config<'_>, out: &mut Sink<'_>) {
    for window in config
        .windows
        .iter()
        .filter(|window| window.showing == Showing::Hides)
    {
        let Some(binding) = config
            .element(window.root)
            .and_then(|root| root.binding("shown-while"))
        else {
            continue;
        };
        for used in &binding.uses {
            let Some((global, id)) = config.read_of(used) else {
                continue;
            };
            if config.followed.contains(&(global.name, id)) {
                continue;
            }
            let read = format!("{}.{}", global.name, used.name);
            let name = config.window_name(window);
            out.warning(
                binding.at,
                format!("`shown-while` of window `{name}` cannot change"),
            )
            .note(format!(
                "no counting window keeps `{read}` current while `{name}` is hidden"
            ))
            .help(format!(
                "read `{read}` in a `Logic` window, or in a window that is shown"
            ));
        }
    }
}

pub(crate) const REVEAL_EDGE_WITHOUT_EDGE: Rule = Rule {
    name: "reveal-edge-without-edge",
    group: Group::Windows,
    summary: "`reveal-edge` on a window anchored to no single edge does nothing.",
    renderers: Renderers::Both,
    run: reveal_edge_without_edge,
};

/// A `reveal-edge` on a window whose anchors give it no edge: anchored to none, to two opposite
/// sides only, or to a corner. Silent where `anchors` isn't a literal.
fn reveal_edge_without_edge(config: &Config<'_>, out: &mut Sink<'_>) {
    for window in &config.windows {
        let Some(reveal) = config.window_binding(window, "reveal-edge") else {
            continue;
        };
        if reveal.literal.as_ref().is_some_and(Literal::is_zero) {
            continue;
        }
        let Some([top, bottom, left, right]) = window.anchors else {
            continue;
        };
        let anchor = atria_wayland::Anchor {
            top,
            bottom,
            left,
            right,
        };
        if anchor.edge().is_none() {
            out.warning(
                reveal.at,
                format!(
                    "`reveal-edge` does nothing on window `{}`",
                    config.window_name(window)
                ),
            )
            .note("its anchors give it no edge")
            .help(
                "anchor the window to one side, such as `bottom: true` with `left` and `right` to \
                 stretch along it",
            );
        }
    }
}

pub(crate) const LOCK_TRANSPARENT: Rule = Rule {
    name: "lock-transparent",
    group: Group::Windows,
    summary: "A lock window's `background` is not opaque, so the lock shows no desktop.",
    renderers: Renderers::Both,
    run: lock_transparent,
};

/// A `LockWindow` whose `background` is a constant with alpha below 1.
fn lock_transparent(config: &Config<'_>, out: &mut Sink<'_>) {
    for window in config
        .windows
        .iter()
        .filter(|window| window.kind == WindowKind::Lock)
    {
        let Some(background) = config.window_binding(window, "background") else {
            continue;
        };
        if background
            .literal
            .as_ref()
            .is_some_and(Literal::is_translucent)
        {
            out.warning(
                background.at,
                format!(
                    "the `background` of lock window `{}` is not opaque",
                    config.window_name(window)
                ),
            )
            .note("the compositor shows only its own colour behind a lock")
            .help("use an opaque `background`");
        }
    }
}
