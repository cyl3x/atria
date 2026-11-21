//! How a window's `xdg_toplevel` is set up: its app id, whether it is floating, who draws its
//! frame, and the mapping from what Slint says (title, layout constraints) and what the compositor
//! configures to what the protocol takes.
//!
//! Tiling compositors float a window that asks for a fixed size, and sway and Hyprland read that
//! at map: the minimum and maximum size go out before the first buffer, which is why a
//! [`ToplevelConfig::floating`] window sends its preferred size as both.

use std::num::NonZeroU32;

use slint::{LogicalSize, SharedString};
use smithay_client_toolkit::shell::xdg::window::{DecorationMode, WindowDecorations};

use crate::scale::ceil_u32;

/// Who draws a toplevel's title bar and border.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Decorations {
    /// The window's content draws its own frame. The compositor decides what it adds: sway adds
    /// none to a floating window and always decorates a tiled one.
    #[default]
    Client,
    /// The compositor draws the title bar and border where it does that at all (`xdg-decoration`);
    /// sway honours the request only for floating windows.
    Server,
}

/// How a window is a toplevel: a window of the compositor's, placed and focused by it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToplevelConfig {
    /// The application id compositors match rules against and window lists show.
    pub app_id: String,
    /// Asks for a fixed size, the content's preferred one: tiling compositors float and centre a
    /// window like that, and it can't be resized. A window without it tiles and resizes where the
    /// compositor tiles.
    pub floating: bool,
    /// Who draws its frame.
    pub decorations: Decorations,
}

impl Default for ToplevelConfig {
    fn default() -> Self {
        Self {
            app_id: "atria".into(),
            floating: false,
            decorations: Decorations::default(),
        }
    }
}

/// What Slint's `Window` has that a toplevel tells the compositor: the title and the layout's
/// minimum and maximum size.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Properties {
    pub(crate) title: SharedString,
    pub(crate) min: Option<LogicalSize>,
    pub(crate) max: Option<LogicalSize>,
}

impl Properties {
    /// Takes `new`; whether anything changed.
    pub(crate) fn update(&mut self, new: Self) -> bool {
        std::mem::replace(self, new) != *self
    }
}

/// The minimum and maximum size a toplevel has told the compositor, in logical pixels; `None` is
/// the protocol's 0, no limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Hints {
    pub(crate) min: Option<(u32, u32)>,
    pub(crate) max: Option<(u32, u32)>,
}

/// The size hints for a window whose layout has `min` and `max` and whose content wants
/// `preferred`. A floating window's are both its preferred size. The maximum never lies below the
/// minimum on an axis it limits, which the protocol makes an error.
pub(crate) fn size_hints(
    min: Option<LogicalSize>,
    max: Option<LogicalSize>,
    preferred: (u32, u32),
    floating: bool,
) -> Hints {
    if floating {
        let fixed = (preferred.0.max(1), preferred.1.max(1));
        return Hints {
            min: Some(fixed),
            max: Some(fixed),
        };
    }
    let size = |size: LogicalSize| (ceil_u32(size.width), ceil_u32(size.height));
    let min = min.map(size);
    let max = max.map(size).map(|(width, height)| {
        let (min_width, min_height) = min.unwrap_or_default();
        (
            if width == 0 { 0 } else { width.max(min_width) },
            if height == 0 {
                0
            } else {
                height.max(min_height)
            },
        )
    });
    Hints { min, max }
}

/// The size a configure leaves the window: the compositor's on an axis it names, the content's
/// (`ours`) on one it leaves open (0 in the protocol).
pub(crate) fn configured_size(
    given: (Option<NonZeroU32>, Option<NonZeroU32>),
    ours: (u32, u32),
) -> (u32, u32) {
    (
        given.0.map_or(ours.0.max(1), NonZeroU32::get),
        given.1.map_or(ours.1.max(1), NonZeroU32::get),
    )
}

/// The longest title or app id sent: a Wayland message over 4096 bytes ends the connection.
const MAX_TEXT_BYTES: usize = 1024;

/// `text` cut to what a message may carry, at a character boundary.
pub(crate) fn bounded(text: &str) -> &str {
    let end = text
        .char_indices()
        .map(|(start, character)| start + character.len_utf8())
        .take_while(|end| *end <= MAX_TEXT_BYTES)
        .last()
        .unwrap_or(0);
    text.get(..end).unwrap_or_default()
}

/// The decoration request `decorations` makes at creation.
pub(crate) fn window_decorations(decorations: Decorations) -> WindowDecorations {
    match decorations {
        Decorations::Client => WindowDecorations::RequestClient,
        Decorations::Server => WindowDecorations::RequestServer,
    }
}

/// The decoration mode `decorations` asks a toplevel for once it exists.
pub(crate) fn decoration_mode(decorations: Decorations) -> DecorationMode {
    match decorations {
        Decorations::Client => DecorationMode::Client,
        Decorations::Server => DecorationMode::Server,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(width: f32, height: f32) -> LogicalSize {
        LogicalSize::new(width, height)
    }

    #[test]
    fn a_title_that_changes_with_the_size_limits_is_kept() {
        let mut properties = Properties::default();
        let first = Properties {
            title: "General".into(),
            min: Some(size(300.0, 200.0)),
            max: None,
        };
        assert!(properties.update(first.clone()));
        assert_eq!(properties, first);
        assert!(!properties.update(first));
        let both = Properties {
            title: "Displays".into(),
            min: Some(size(500.0, 400.0)),
            max: None,
        };
        assert!(properties.update(both.clone()));
        assert_eq!(properties.title, "Displays");
        assert_eq!(properties, both);
    }

    #[test]
    fn a_floating_window_fixes_its_size_at_the_preferred_one() {
        let hints = size_hints(
            Some(size(100.0, 50.0)),
            Some(size(900.0, 700.0)),
            (320, 200),
            true,
        );

        assert_eq!(hints.min, Some((320, 200)));
        assert_eq!(hints.max, Some((320, 200)));
    }

    #[test]
    fn a_floating_window_of_no_size_is_one_pixel_not_unlimited() {
        let hints = size_hints(None, None, (0, 0), true);

        assert_eq!(hints.min, Some((1, 1)));
        assert_eq!(hints.max, Some((1, 1)));
    }

    #[test]
    fn a_tiled_window_takes_its_layouts_limits() {
        let hints = size_hints(
            Some(size(100.5, 50.0)),
            Some(size(900.0, 700.0)),
            (320, 200),
            false,
        );

        assert_eq!(hints.min, Some((101, 50)));
        assert_eq!(hints.max, Some((900, 700)));
    }

    #[test]
    fn a_tiled_window_without_limits_sends_none() {
        let hints = size_hints(None, None, (320, 200), false);

        assert_eq!(hints, Hints::default());
    }

    #[test]
    fn a_maximum_below_the_minimum_is_raised_to_it() {
        let hints = size_hints(
            Some(size(300.0, 200.0)),
            Some(size(200.0, 400.0)),
            (320, 200),
            false,
        );

        assert_eq!(hints.min, Some((300, 200)));
        assert_eq!(hints.max, Some((300, 400)));
    }

    #[test]
    fn an_unlimited_axis_stays_unlimited() {
        let hints = size_hints(
            Some(size(300.0, 200.0)),
            Some(size(0.0, 400.0)),
            (320, 200),
            false,
        );

        assert_eq!(hints.max, Some((0, 400)));
    }

    #[test]
    fn a_configure_with_a_size_is_obeyed_exactly() {
        let given = (NonZeroU32::new(640), NonZeroU32::new(480));

        assert_eq!(configured_size(given, (320, 200)), (640, 480));
    }

    #[test]
    fn a_configure_without_a_size_leaves_it_to_the_content() {
        assert_eq!(configured_size((None, None), (320, 200)), (320, 200));
        assert_eq!(configured_size((None, None), (0, 0)), (1, 1));
    }

    #[test]
    fn a_configure_names_one_axis_at_a_time() {
        let given = (NonZeroU32::new(640), None);

        assert_eq!(configured_size(given, (320, 200)), (640, 200));
    }

    #[test]
    fn a_long_title_is_cut_at_a_character_boundary() {
        let title = "é".repeat(MAX_TEXT_BYTES);

        let cut = bounded(&title);

        assert_eq!(cut.len(), MAX_TEXT_BYTES);
        assert_eq!(bounded("short"), "short");
        assert_eq!(bounded(""), "");
    }

    #[test]
    fn decorations_become_a_request_for_that_mode() {
        assert_eq!(
            window_decorations(Decorations::Client),
            WindowDecorations::RequestClient
        );
        assert_eq!(
            window_decorations(Decorations::Server),
            WindowDecorations::RequestServer
        );
        assert_eq!(decoration_mode(Decorations::Client), DecorationMode::Client);
        assert_eq!(decoration_mode(Decorations::Server), DecorationMode::Server);
    }
}
