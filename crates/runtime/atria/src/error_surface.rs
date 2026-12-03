//! The window shown when the config fails to load at startup: its errors instead of nothing. It's
//! built in and imports nothing, so a broken config or library can't break it.

use std::path::{Path, PathBuf};

use atria_wayland::{Anchor, Handle, Layer, LayerConfig};
use slint::{ComponentHandle, SharedString};
use slint_interpreter::{Compiler, ComponentInstance, Value};

use atria_core::Diagnostic;

/// The error window's namespace, which element queries know it by; no window of the config has it.
pub(crate) const NAMESPACE: &str = "atria-error";

const SOURCE: &str = r#"
export component ErrorWindow inherits Window {
    in property <string> message;
    in property <string> hint;
    background: #1d2021;
    VerticalLayout {
        padding: 12px;
        spacing: 6px;
        Text { text: "atria: the config doesn't load"; color: #fb4934; font-size: 15px; font-weight: 700; accessible-id: "title"; }
        Text { text: message; color: #ebdbb2; font-size: 13px; wrap: word-wrap; accessible-id: "message"; }
        Text { text: hint; color: #a89984; font-size: 12px; accessible-id: "hint"; }
    }
}
"#;

/// The shown error window; hidden when dropped.
pub(crate) struct ErrorSurface(ComponentInstance);

impl ErrorSurface {
    /// Shows `errors` along the top of the screen, with how the fix gets loaded: a save under
    /// `hot_reload`, `atria msg reload` otherwise. `None`, logged, when even this window fails.
    pub(crate) fn show(
        platform: &Handle,
        errors: &[Diagnostic],
        dir: &Path,
        hot_reload: bool,
    ) -> Option<Self> {
        let result = spin_on::spin_on(
            Compiler::default().build_from_source(SOURCE.into(), PathBuf::from("error.slint")),
        );
        let Some(definition) = result.component("ErrorWindow") else {
            for diagnostic in result.diagnostics() {
                tracing::error!(%diagnostic, "the built-in error window doesn't compile");
            }
            return None;
        };
        let instance = definition
            .create()
            .inspect_err(|error| {
                tracing::error!(
                    error = error as &dyn std::error::Error,
                    "creating the error window"
                );
            })
            .ok()?;
        let config = LayerConfig {
            namespace: NAMESPACE.into(),
            layer: Layer::Overlay,
            anchor: Anchor {
                top: true,
                bottom: false,
                left: true,
                right: true,
            },
            ..LayerConfig::default()
        };
        if let Err(error) = platform.set_layer(instance.window(), config) {
            tracing::error!(
                error = &error as &dyn std::error::Error,
                "placing the error window"
            );
            return None;
        }
        let hint = if hot_reload {
            "Save a fix and the config loads again."
        } else {
            "Fix it and run `atria msg reload`."
        };
        if let Err(error) = instance.set_property("hint", Value::String(hint.into())) {
            tracing::error!(
                error = &error as &dyn std::error::Error,
                "updating the error window"
            );
        }
        let surface = Self(instance);
        surface.update(errors, dir);
        if let Err(error) = surface.0.show() {
            tracing::error!(
                error = &error as &dyn std::error::Error,
                "showing the error window"
            );
            return None;
        }
        Some(surface)
    }

    /// The window's instance, for element queries.
    pub(crate) fn instance(&self) -> &ComponentInstance {
        &self.0
    }

    /// Replaces the errors shown, each as one line with its path relative to `dir`, and the help
    /// on a line of its own.
    pub(crate) fn update(&self, errors: &[Diagnostic], dir: &Path) {
        let message = Value::String(SharedString::from(lines(errors, dir)));
        if let Err(error) = self.0.set_property("message", message) {
            tracing::error!(
                error = &error as &dyn std::error::Error,
                "updating the error window"
            );
        }
    }
}

fn lines(errors: &[Diagnostic], dir: &Path) -> String {
    let mut text = Vec::new();
    for error in errors {
        text.push(error.short(dir));
        if let Some(help) = &error.help {
            text.push(format!("help: {help}"));
        }
    }
    text.join("\n")
}

impl Drop for ErrorSurface {
    fn drop(&mut self) {
        if let Err(error) = self.0.hide() {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "hiding the error window"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_a_line_with_its_help_below() {
        let error = Diagnostic::error("msg")
            .at(atria_core::Span {
                path: "/c/shell.slint".into(),
                place: None,
            })
            .help("fix it");
        assert_eq!(
            lines(&[error, Diagnostic::error("other")], Path::new("/c")),
            "shell.slint: error: msg\nhelp: fix it\nerror: other"
        );
    }
}
