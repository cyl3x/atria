//! [`Shell::check`](crate::Shell::check): loads a config the way the runtime does, without a
//! display, services, or IPC, and reports what the runtime would have logged or shown as an
//! error. Run when a system or home configuration is built, so a broken config fails the build
//! instead of the login. With stats, the config's numbers follow: compile time, heap before and
//! after the compile, what was compiled, and what creating each window kind once cost on the
//! software renderer.

use std::path::Path;
use std::rc::Rc;

use atria_core::{Diagnostic, Place, Severity, Span};
use atria_framework::{Problem, Settings, ShellWindow as _};
use atria_ipc::{Config, Instances, WindowStats};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint_interpreter::ComponentDefinition;

use crate::bridge::{Context, Kind};
use crate::commands::Commands;
use crate::deferrals::Deferrals;
use crate::library::{Library, RUNTIME_GLOBALS};
use crate::registry::Registry;
use crate::services::Services;
use crate::{config, heap, stats};

/// Windows that render nothing: creating a window needs a platform, and the check has no display.
struct Headless;

thread_local! {
    static HEADLESS_INSTALLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Slint takes one platform per thread: a later check on the thread reuses this one, and any
/// other platform that is installed already is an error.
fn install_headless() -> Result<(), slint::platform::SetPlatformError> {
    if HEADLESS_INSTALLED.get() {
        return Ok(());
    }
    slint::platform::set_platform(Box::new(Headless))?;
    HEADLESS_INSTALLED.set(true);
    Ok(())
}

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// The numbers a check reports on request.
#[derive(Debug)]
pub struct Measured {
    /// What loading the config cost.
    pub config: Config,
    /// What creating each window kind once cost, on the software renderer.
    pub windows: Vec<WindowStats>,
}

/// What [`Shell::check`](crate::Shell::check) found.
#[derive(Debug)]
pub struct Checked {
    /// What is wrong, then the lints. Only errors fail the check.
    pub diagnostics: Vec<Diagnostic>,
    /// The config's numbers, when asked for and once it compiled.
    pub measured: Option<Measured>,
}

impl Checked {
    /// Whether the config has an error; warnings don't count.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Error)
    }
}

/// Whether a check also measures the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Numbers {
    Skip,
    Measure,
}

/// Checks the config in `dir` against `registry`'s services, with its numbers when `numbers`
/// says so.
pub(crate) fn run(registry: &Rc<Registry>, dir: &Path, numbers: Numbers) -> Checked {
    let (diagnostics, measured) = problems(registry, dir, numbers);
    Checked {
        diagnostics,
        measured,
    }
}

/// What is wrong with the config in `dir`, and its warnings; only the errors fail
/// the check. With [`Numbers::Measure`], also the numbers, once the config compiled.
fn problems(
    registry: &Rc<Registry>,
    dir: &Path,
    numbers: Numbers,
) -> (Vec<Diagnostic>, Option<Measured>) {
    let mut found = Vec::new();
    let settings_path = dir.join("settings.toml");
    let settings = Settings::load(&settings_path);
    match &settings {
        Ok(settings) => found.extend(lock_problem(settings, &settings_path)),
        Err(problem) => found.push(from_problem(problem)),
    }
    let library = Rc::new(Library::new(registry.definitions()));
    let before_compile = stats::mark();
    let compiled = match config::compile(dir, &library) {
        Ok(compiled) => compiled,
        Err(diagnostics) => {
            found.extend(diagnostics);
            return (found, None);
        }
    };
    let after_compile = stats::mark();
    heap::release_freed();
    let after_trim = stats::mark();
    let mut config = Config {
        loads: 1,
        compile_ms: u64::try_from(compiled.elapsed.as_millis()).unwrap_or(u64::MAX),
        before_compile,
        after_compile,
        after_trim,
        compile_heap: 0,
        size: compiled.size,
    };
    config.add_compile_heap(&before_compile, &after_trim);
    found.extend(findings(registry, dir, &library, &compiled));
    if let Err(source) = install_headless() {
        found.push(Diagnostic::error(format!("setting up the check: {source}")));
        return (found, None);
    }
    let services = Services::inert(Rc::clone(registry), Commands::new().0);
    let context = Rc::new(Context {
        commands: Commands::new().0,
        events: services.event_names(),
        library: RUNTIME_GLOBALS
            .iter()
            .copied()
            .chain(registry.tables().globals().map(|(global, _)| global))
            .collect(),
        services,
        deferrals: Deferrals::default(),
        shared: None,
    });
    let mut settings = settings.ok();
    let mut windows = Vec::new();
    for definition in compiled.windows {
        let kind = Kind::new(definition, Rc::clone(&context));
        let window = match kind.build() {
            Ok(window) => window,
            Err(source) => {
                found.push(Diagnostic::error(format!(
                    "window {}: {source}",
                    atria_framework::WindowKind::name(&kind)
                )));
                continue;
            }
        };
        if numbers == Numbers::Measure {
            let placement = window.placement();
            let costs = window.costs();
            windows.push(WindowStats {
                namespace: placement.layer.namespace,
                kind: atria_framework::WindowKind::name(&kind).to_owned(),
                instances: if placement.per_output {
                    Instances::PerOutput
                } else {
                    Instances::Single
                },
                starts_hidden: placement.starts_hidden,
                creation_heap: costs.creation_heap,
                creation_rss: costs.creation_rss,
                title: window.title(),
                ..WindowStats::default()
            });
        }
        // the Settings global is the config's, the same in every window: one is enough
        if let Some(settings) = settings.take() {
            found.extend(
                window
                    .set_settings(&settings)
                    .into_iter()
                    .map(|(position, message)| {
                        from_problem(&Problem {
                            path: settings_path.clone(),
                            position,
                            message,
                        })
                    }),
            );
        }
    }
    (
        found,
        (numbers == Numbers::Measure).then_some(Measured { config, windows }),
    )
}

/// What is wrong with the `atria.lock` table, which the running shell logs as it falls back.
fn lock_problem(settings: &Settings, path: &Path) -> Option<Diagnostic> {
    let reason = atria_lock::methods::from_settings(settings.runtime("lock")).err()?;
    Some(from_problem(&Problem {
        path: path.to_path_buf(),
        position: None,
        message: format!(
            "the `atria.lock` table isn't valid: {reason}; the lock has the password method only"
        ),
    }))
}

/// What is wrong with the script globals `first`, a window of the config, declares.
fn script_problems(registry: &Registry, first: Option<&ComponentDefinition>) -> Vec<Diagnostic> {
    let Some(first) = first else {
        return Vec::new();
    };
    let library: Vec<&str> = RUNTIME_GLOBALS
        .iter()
        .copied()
        .chain(registry.tables().globals().map(|(global, _)| global))
        .collect();
    crate::services::scripts::declare(first, &library)
        .problems
        .into_iter()
        .map(Diagnostic::error)
        .collect()
}

/// The compile's warnings, the errors of the components no window uses, and the scripts' problems.
fn findings(
    registry: &Rc<Registry>,
    dir: &Path,
    library: &Rc<Library>,
    compiled: &config::Compiled,
) -> Vec<Diagnostic> {
    let mut found = compiled.warnings.clone();
    found.extend(config::unreached(dir, library));
    found.extend(script_problems(registry, compiled.windows.first()));
    found
}

fn from_problem(problem: &Problem) -> Diagnostic {
    Diagnostic::error(problem.message.clone()).at(Span {
        path: problem.path.clone(),
        place: problem.position,
    })
}

/// `path:line:column: `, `path: ` or nothing, by what the diagnostic knows of its place.
fn prefix(diagnostic: &Diagnostic) -> String {
    match &diagnostic.primary {
        Some(Span {
            path,
            place: Some(Place { line, column, .. }),
        }) => format!("{}:{line}:{column}: ", path.display()),
        Some(Span { path, place: None }) => format!("{}: ", path.display()),
        None => String::new(),
    }
}

/// The diagnostic's place and message.
pub(crate) fn located(diagnostic: &Diagnostic) -> String {
    format!("{}{}", prefix(diagnostic), diagnostic.message)
}

/// The text `atria check` prints for `diagnostic`: its severity, place and message, with the
/// severity after the place and followed by the rule for a lint, and the lint's help on a line of
/// its own.
#[must_use]
pub fn line(diagnostic: &Diagnostic) -> String {
    let severity = match diagnostic.severity {
        Severity::Error => "error",
        Severity::Warning => "warning",
    };
    let Some(code) = diagnostic.code else {
        return format!("{severity}: {}", located(diagnostic));
    };
    let mut text = format!(
        "{}{severity}[{code}]: {}",
        prefix(diagnostic),
        diagnostic.message
    );
    if let Some(help) = &diagnostic.help {
        text.push_str("\n  help: ");
        text.push_str(help);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(severity: Severity, primary: Option<Span>) -> Diagnostic {
        Diagnostic {
            severity,
            code: None,
            message: "msg".into(),
            primary,
            labels: Vec::new(),
            notes: Vec::new(),
            help: None,
        }
    }

    fn at(place: Option<Place>) -> Span {
        Span {
            path: "/c/shell.slint".into(),
            place,
        }
    }

    const PLACE: Place = Place {
        start: 4,
        end: 9,
        line: 2,
        column: 5,
        end_line: 2,
        end_column: 10,
    };

    #[test]
    fn an_error_with_a_place_prints_it() {
        let diagnostic = found(Severity::Error, Some(at(Some(PLACE))));
        assert_eq!(line(&diagnostic), "error: /c/shell.slint:2:5: msg");
    }

    #[test]
    fn an_error_with_a_file_only_prints_the_file() {
        assert_eq!(
            line(&found(Severity::Error, Some(at(None)))),
            "error: /c/shell.slint: msg"
        );
    }

    #[test]
    fn a_warning_without_a_file_prints_the_message() {
        assert_eq!(line(&found(Severity::Warning, None)), "warning: msg");
        assert_eq!(line(&found(Severity::Error, None)), "error: msg");
    }

    #[test]
    fn a_warning_with_a_place_prints_it() {
        let diagnostic = found(Severity::Warning, Some(at(Some(PLACE))));
        assert_eq!(line(&diagnostic), "warning: /c/shell.slint:2:5: msg");
    }

    #[test]
    fn a_lint_prints_its_rule_and_its_help() {
        let lint = Diagnostic {
            code: Some("size-animated"),
            help: Some("animate `x`".into()),
            ..found(Severity::Warning, Some(at(Some(PLACE))))
        };
        assert_eq!(
            line(&lint),
            "/c/shell.slint:2:5: warning[size-animated]: msg\n  help: animate `x`"
        );
    }
}
