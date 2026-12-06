//! The lints of `atria check`: pitfalls that compile fine but cost wakeups or behave wrongly,
//! found in the compiler's object tree of the config (`config::resolved`) against what the
//! services' definitions declare. They are warnings and never run at the shell's start. A comment
//! `// atria: allow(<rule>)` on the line of a finding or the line before silences that rule
//! there; one that silences nothing is a finding itself. The rules' names are public interface.

use std::{collections::BTreeSet, fmt::Write as _, path::Path, rc::Rc};

use atria_core::definition::{Definition, GlobalDef};
use atria_core::runtime::Tables;
use atria_core::{Diagnostic, Label, Severity, Span};

use view::{At, Config, File};

use crate::config;
use crate::library::Library;

mod allows;
mod bindings;
mod cost;
mod demand;
mod events;
mod input;
mod library_elements;
mod tree;
mod view;
mod windows;

/// A lint rule: its name is what `// atria: allow(<rule>)` takes and what the reference lists.
pub(crate) struct Rule {
    pub(crate) name: &'static str,
    pub(crate) group: Group,
    pub(crate) summary: &'static str,
    pub(crate) renderers: Renderers,
    pub(crate) run: fn(&Config<'_>, &mut Sink<'_>),
}

/// The renderers a rule is about: `check --renderer gpu` skips a software rule, and the default
/// check skips a GPU one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Renderers {
    Both,
    /// The GPU renderer draws what the software one leaves out.
    Software,
    /// The cost is the GPU renderer's.
    Gpu,
}

impl Renderers {
    pub(crate) fn runs(self, gpu: bool) -> bool {
        match self {
            Self::Both => true,
            Self::Software => !gpu,
            Self::Gpu => gpu,
        }
    }
}

/// Where a rule reports into: the findings, named after the rule.
pub(crate) struct Sink<'a> {
    rule: &'static str,
    found: &'a mut Vec<Finding>,
}

impl Sink<'_> {
    /// A warning at `at`, recorded when the statement ends: the rule adds its help and anchors
    /// first.
    pub(crate) fn warning(&mut self, at: Option<At>, message: impl Into<String>) -> Warning<'_> {
        Warning {
            found: &mut *self.found,
            finding: Finding {
                rule: self.rule,
                at,
                message: message.into(),
                ..Finding::default()
            },
        }
    }
}

/// A finding being built, recorded when it is dropped: at the end of the statement that made it.
pub(crate) struct Warning<'a> {
    found: &'a mut Vec<Finding>,
    finding: Finding,
}

impl Warning<'_> {
    pub(crate) fn help(mut self, help: impl Into<String>) -> Self {
        self.finding.help = help.into();
        self
    }

    /// Why it matters.
    pub(crate) fn note(mut self, note: impl Into<String>) -> Self {
        self.finding.notes.push(note.into());
        self
    }

    /// What the place `at` is; a label at the finding's own place labels it. Skipped without a
    /// place.
    pub(crate) fn label(mut self, at: Option<At>, text: impl Into<String>) -> Self {
        if let Some(at) = at {
            self.finding.labels.push((at, text.into()));
        }
        self
    }

    pub(crate) fn declared(mut self, declaration: Option<At>) -> Self {
        self.finding.declaration = declaration;
        self
    }
}

impl Drop for Warning<'_> {
    fn drop(&mut self) {
        self.found.push(std::mem::take(&mut self.finding));
    }
}

/// The reference's sections.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Group {
    Demand,
    Events,
    Windows,
    Cost,
    Bindings,
    LibraryElements,
    Input,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Self::Demand => "Demand",
            Self::Events => "Events",
            Self::Windows => "Windows",
            Self::Cost => "Cost",
            Self::Bindings => "Bindings and lists",
            Self::LibraryElements => "Library elements",
            Self::Input => "Input",
        }
    }
}

/// Every rule, in the reference's order.
pub(crate) const RULES: &[Rule] = &[
    demand::ACTIVITY_MISSING,
    demand::ACTIVITY_OUTSIDE_LOGIC,
    demand::QUERY_IN_HANDLER,
    demand::ACTION_ARGUMENT_REFUSED,
    events::EVENT_UNKNOWN,
    events::EVENT_SIGNATURE,
    windows::SHOWN_WHILE_STARTS_SHOWN,
    windows::SHOWN_WHILE_READS_WATCHED,
    windows::REVEAL_EDGE_WITHOUT_EDGE,
    windows::LOCK_TRANSPARENT,
    cost::TIMER_WHILE_HIDDEN,
    cost::TIMER_RESTARTED_WHILE_STOPPED,
    cost::SIZE_ANIMATED,
    cost::FOR_LONG,
    cost::MEASURE_WHILE_HIDDEN,
    cost::RATE_OVERRIDDEN,
    cost::TRANSFORM_NOT_DRAWN,
    cost::BACKDROP_BLUR_NOT_DRAWN,
    cost::CALL_PER_FRAME,
    cost::TEXT_TRANSFORM_UNCACHED,
    bindings::BOUND_ASSIGNED,
    bindings::LIST_FIELD_UNKNOWN,
    bindings::LIST_PATTERN_INVALID,
    allows::ALLOW_UNUSED,
    library_elements::SECRET_FIELD_HANDLER_REPLACED,
    library_elements::CLICK_AREA_HANDLER_REPLACED,
    input::FOCUS_SCOPE_OVER_AREAS,
];

const REFERENCE_INTRO: &str = "Every rule of `atria check`, by the name `// atria: allow(<rule>)` takes. Each is a warning that `atria check --deny-warnings` turns into exit code 1. What each finds, an example and the fix are in the [lints guide](../lints.md); the names are stable like the rest of the public interface.";

/// The reference page of the rules.
pub(crate) fn reference_page() -> crate::Page {
    let mut markdown =
        format!("# Lints\n\n{REFERENCE_INTRO}\n\n| Rule | Group | Finds |\n|---|---|---|\n");
    for rule in RULES {
        let (name, group, summary) = (rule.name, rule.group.title(), rule.summary);
        let _infallible = writeln!(
            markdown,
            "| [`{name}`](../lints.md#{name}) | {group} | {summary} |"
        );
    }
    crate::Page {
        path: "lints.md".into(),
        markdown,
    }
}

/// The lints of the config in `dir` against the services `definitions`, whose names `tables`
/// looks up, in file and position order; none when it doesn't compile.
pub(crate) fn run<'a>(
    library: &Rc<Library>,
    definitions: impl IntoIterator<Item = &'a Definition>,
    tables: &Tables,
    dir: &Path,
    gpu: bool,
) -> Vec<Diagnostic> {
    let Some(resolved) = config::resolved(dir, library) else {
        return Vec::new();
    };
    let globals: Vec<&GlobalDef> = definitions
        .into_iter()
        .flat_map(|definition| &definition.globals)
        .collect();
    let Some(config) = tree::view(&resolved, globals, tables) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for rule in RULES.iter().filter(|rule| rule.renderers.runs(gpu)) {
        let mut sink = Sink {
            rule: rule.name,
            found: &mut found,
        };
        (rule.run)(&config, &mut sink);
    }
    let mut used = Used::new();
    let mut found: Vec<Diagnostic> = found
        .into_iter()
        .filter_map(|finding| diagnostic(&config.files, finding, &mut used))
        .collect();
    let mut stale = Vec::new();
    allows::unused(
        &config,
        &used,
        gpu,
        &mut Sink {
            rule: allows::ALLOW_UNUSED.name,
            found: &mut stale,
        },
    );
    found.extend(
        stale
            .into_iter()
            .filter_map(|finding| diagnostic(&config.files, finding, &mut Used::new())),
    );
    found.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
    found.dedup_by(|a, b| sort_key(a) == sort_key(b));
    found
}

/// What a rule found. `declaration` is a second place where an allow comment silences it.
#[derive(Default)]
struct Finding {
    rule: &'static str,
    at: Option<At>,
    declaration: Option<At>,
    message: String,
    labels: Vec<(At, String)>,
    notes: Vec<String>,
    help: String,
}

/// The allow comments that silenced a finding, as (file, line, rule).
type Used = BTreeSet<(usize, usize, &'static str)>;

/// `None` without a place, outside the config's files, or when allowed; the allows that silence
/// it go into `used`.
fn diagnostic(files: &[File], finding: Finding, used: &mut Used) -> Option<Diagnostic> {
    let at = finding.at?;
    let file = files.get(at.file)?;
    if !file.config {
        return None;
    }
    let by_place = allowed(files, at, finding.rule, used);
    let by_declaration = finding
        .declaration
        .is_some_and(|declaration| allowed(files, declaration, finding.rule, used));
    if by_place || by_declaration {
        return None;
    }
    Some(Diagnostic {
        severity: Severity::Warning,
        code: Some(finding.rule),
        message: finding.message,
        primary: Some(Span {
            path: file.path.clone(),
            place: Some(at.place),
        }),
        labels: finding
            .labels
            .into_iter()
            .filter_map(|(at, text)| {
                Some(Label {
                    span: Span {
                        path: files.get(at.file)?.path.clone(),
                        place: Some(at.place),
                    },
                    text,
                })
            })
            .collect(),
        notes: finding.notes,
        help: Some(finding.help),
    })
}

/// The order lints print in: file, line, column, rule, message, help.
fn sort_key(lint: &Diagnostic) -> impl Ord + '_ {
    let place = lint.primary.as_ref().and_then(|span| span.place);
    (
        lint.primary.as_ref().map(|span| span.path.as_path()),
        place.map_or(0, |place| place.line),
        place.map_or(0, |place| place.column),
        lint.code,
        &lint.message,
        lint.help.as_deref(),
    )
}

/// Whether a comment on the line of `at` or the line before allows `rule`; each that does goes
/// into `used`.
fn allowed(files: &[File], at: At, rule: &'static str, used: &mut Used) -> bool {
    let Some(file) = files.get(at.file) else {
        return false;
    };
    let mut allowed = false;
    for number in [at.place.line.saturating_sub(1), at.place.line] {
        let allows_it = number
            .checked_sub(1)
            .and_then(|index| file.text.lines().nth(index))
            .and_then(allow_comment)
            .is_some_and(|comment| comment.names.split(',').any(|name| name.trim() == rule));
        if allows_it {
            used.insert((at.file, number, rule));
            allowed = true;
        }
    }
    allowed
}

/// `// atria: allow(…)` in a line.
struct AllowComment<'a> {
    /// The byte after `allow(`.
    names_at: usize,
    /// What the parentheses hold.
    names: &'a str,
}

fn allow_comment(line: &str) -> Option<AllowComment<'_>> {
    const MARKER: &str = "atria: allow(";
    let comment = line.find("//")? + "//".len();
    let names_at = comment + line.get(comment..)?.find(MARKER)? + MARKER.len();
    let rest = line.get(names_at..)?;
    Some(AllowComment {
        names_at,
        names: rest.get(..rest.find(')')?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_allow_comment_names_its_rules() {
        let names = |line| allow_comment(line).map(|comment| comment.names);
        assert_eq!(names("    // atria: allow(for-long)"), Some("for-long"));
        assert_eq!(
            names("x: 1; // atria: allow(a, for-long)"),
            Some("a, for-long")
        );
        assert_eq!(names("// allow(for-long)"), None);
        assert_eq!(names("atria: allow(for-long)"), None);
    }

    use std::path::PathBuf;
    use std::sync::Arc;

    use crate::Shell;
    use crate::services::tests::sample::{Backend, Sample};

    fn fixtures() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/configs")
    }

    /// The built-in services and the test service, on the config in `dir`.
    fn shell(dir: &Path) -> Shell {
        shell_for(dir, false)
    }

    fn shell_for(dir: &Path, gpu: bool) -> Shell {
        let renderer = if gpu {
            crate::Renderer::Gpu
        } else {
            crate::Renderer::default()
        };
        Shell::builder()
            .service::<Sample>(Arc::new(Backend::default()))
            .renderer(renderer)
            .config_dir(dir)
            .build()
            .unwrap()
    }

    /// Whether the check of `rule` runs only with the GPU renderer.
    fn gpu_only(rule: &str) -> bool {
        RULES
            .iter()
            .any(|each| each.name == rule && each.renderers == Renderers::Gpu)
    }

    /// The lints of the config in `dir`, which must check clean.
    fn all_in(dir: &Path) -> Vec<Diagnostic> {
        all_in_for(dir, false)
    }

    fn all_in_for(dir: &Path, gpu: bool) -> Vec<Diagnostic> {
        let shell = shell_for(dir, gpu);
        let checked = shell.check().unwrap();
        assert!(
            !checked.failed(),
            "{}: {:?}",
            dir.display(),
            checked.diagnostics
        );
        shell.lint_for(gpu).unwrap()
    }

    /// The `rule` lints of the config in `dir`, as `rule line:column`: a rule added later may
    /// fire on the same config.
    fn found_in(dir: &Path, rule: &str) -> Vec<String> {
        all_in_for(dir, gpu_only(rule))
            .iter()
            .filter(|lint| lint.code == Some(rule))
            .map(|lint| {
                let place = lint.primary.as_ref().and_then(|span| span.place).unwrap();
                format!("{rule} {}:{}", place.line, place.column)
            })
            .collect()
    }

    /// The `rule` lints of `tests/configs/lint-<rule>`.
    fn found(rule: &str) -> Vec<String> {
        found_in(&fixtures().join(format!("lint-{rule}")), rule)
    }

    /// The printed `rule` lints of `tests/configs/lint-<rule>`, help lines included.
    fn printed(rule: &str) -> String {
        all_in_for(&fixtures().join(format!("lint-{rule}")), gpu_only(rule))
            .iter()
            .filter(|lint| lint.code == Some(rule))
            .map(|lint| {
                let help = lint.help.as_deref().unwrap_or_default();
                format!("{}\nhelp: {help}", lint.short(Path::new("")))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_lint_spans_the_element_at_fault() {
        let dir = fixtures().join("lint-timer-while-hidden");
        let source = std::fs::read_to_string(dir.join("shell.slint")).unwrap();
        let lints = all_in(&dir);
        let timers: Vec<_> = (lints.iter())
            .filter(|lint| lint.message.starts_with("a `Timer`"))
            .collect();
        assert_ne!(timers, Vec::<&Diagnostic>::new());
        for lint in timers {
            let place = lint.primary.as_ref().unwrap().place.unwrap();
            assert_eq!(source.get(place.start..place.end), Some("Timer"));
        }
    }

    #[test]
    fn every_fixture_shows_only_its_rule() {
        for rule in RULES.iter().map(|rule| rule.name) {
            let lints = all_in_for(&fixtures().join(format!("lint-{rule}")), gpu_only(rule));
            let others: Vec<_> = lints
                .iter()
                .filter(|lint| lint.code != Some(rule))
                .collect();
            assert!(others.is_empty(), "lint-{rule} also shows {others:?}");
            for lint in &lints {
                crate::check::assert_worded(lint);
                assert!(lint.help.is_some(), "{rule}: {}", lint.message);
            }
        }
    }

    #[test]
    fn every_rule_has_its_fixture() {
        for rule in RULES.iter().map(|rule| rule.name) {
            assert!(
                fixtures()
                    .join(format!("lint-{rule}/shell.slint"))
                    .is_file(),
                "{rule}"
            );
        }
    }

    #[test]
    #[ignore = "needs docs/guide"]
    fn the_guide_and_the_reference_name_every_rule() {
        let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide");
        let guide = std::fs::read_to_string(docs.join("lints.md")).unwrap();
        for rule in RULES.iter().map(|rule| rule.name) {
            assert!(guide.contains(&format!("### `{rule}`")), "lints.md: {rule}");
        }
    }

    /// What `atria check` prints for `tests/configs/lint-<rule>`, without colour.
    #[cfg(feature = "cli")]
    fn human_of(rule: &str) -> String {
        let checked = shell_for(&fixtures().join(format!("lint-{rule}")), gpu_only(rule))
            .check()
            .unwrap();
        crate::check::text::human(&checked.diagnostics, &checked.dir, false)
    }

    #[cfg(feature = "cli")]
    #[test]
    #[ignore = "needs docs/guide"]
    fn the_guide_samples_print_as_atria_check_does() {
        let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/guide");
        let guide = std::fs::read_to_string(docs.join("lints.md")).unwrap();
        let blocks: Vec<&str> = guide
            .split("```text\n")
            .skip(1)
            .filter_map(|rest| rest.split_once("```").map(|(block, _)| block.trim_end()))
            .collect();
        for rule in RULES.iter().map(|rule| rule.name) {
            let printed = human_of(rule);
            let marker = format!("warning[{rule}]");
            let samples: Vec<_> = blocks
                .iter()
                .filter(|block| block.contains(&marker))
                .collect();
            assert!(!samples.is_empty(), "lints.md has no sample of {rule}");
            for sample in samples {
                assert!(
                    printed.contains(*sample),
                    "{rule}: the sample\n{sample}\nis not in\n{printed}"
                );
            }
        }
    }

    #[test]
    fn every_rule_has_its_own_name() {
        let names: BTreeSet<_> = RULES.iter().map(|rule| rule.name).collect();
        assert_eq!(names.len(), RULES.len());
    }

    #[test]
    fn every_property_an_activity_fills_names_an_element() {
        let shell = shell(&fixtures());
        for global in shell
            .registry
            .definitions()
            .flat_map(|definition| &definition.globals)
        {
            for property in &global.properties {
                if let Some(element) = property.activity {
                    assert!(
                        shell.registry.tables().element(element).is_some(),
                        "{}.{} names {element}",
                        global.name,
                        property.name
                    );
                }
            }
        }
    }

    #[test]
    fn data_only_an_activity_fills_is_missing_without_its_element() {
        assert_eq!(found("activity-missing"), ["activity-missing 10:18"]);
        let text = printed("activity-missing");
        assert!(
            text.contains("stays empty without a `NetworkSecretAgent`"),
            "{text}"
        );
        assert!(
            text.contains("help: place `NetworkSecretAgent {}` in a `Logic` window"),
            "{text}"
        );
        let placed = tempfile::tempdir().unwrap();
        std::fs::write(
            placed.path().join("shell.slint"),
            "import { LayerWindow, Logic } from \"@atria/lib.slint\";\n\
             import { Network, NetworkSecretAgent } from \"@atria/network.slint\";\n\
             export component Agents inherits Logic { NetworkSecretAgent { } }\n\
             export component Dialog inherits LayerWindow { Text { text: Network.secret-request.id; } }\n",
        )
        .unwrap();
        assert_eq!(
            found_in(placed.path(), "activity-missing"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_query_in_a_handler_is_flagged() {
        assert_eq!(
            found("query-in-handler"),
            [
                "query-in-handler 15:34",
                "query-in-handler 22:32",
                "query-in-handler 30:27"
            ]
        );
    }

    #[test]
    fn a_server_outside_a_logic_window_is_flagged() {
        assert_eq!(
            found("activity-outside-logic"),
            ["activity-outside-logic 12:5", "activity-outside-logic 13:5"]
        );
    }

    #[test]
    fn a_callback_spelled_like_an_event_that_is_none_is_flagged_and_one_that_only_starts_like_the_global_is_not()
     {
        assert_eq!(
            found("event-unknown"),
            ["event-unknown 8:5", "event-unknown 9:5"]
        );
        let text = printed("event-unknown");
        assert!(text.contains("spell it `power-battery-low`"), "{text}");
        assert!(!text.contains("power-countdown"), "{text}");
    }

    #[test]
    fn an_event_handler_with_other_arguments_is_given_the_line_to_paste() {
        assert_eq!(found("event-signature"), ["event-signature 7:5"]);
        let text = printed("event-signature");
        assert!(
            text.contains("help: declare it as `callback power-battery-low(level: float);`"),
            "{text}"
        );
    }

    #[test]
    fn a_timer_and_an_endless_animation_run_in_a_window_that_hides() {
        assert_eq!(
            found("timer-while-hidden"),
            ["timer-while-hidden 9:5", "timer-while-hidden 11:17"]
        );
    }

    #[test]
    fn an_assignment_removes_a_binding_that_follows_other_properties() {
        assert_eq!(
            found("bound-assigned"),
            [
                "bound-assigned 15:13",
                "bound-assigned 51:29",
                "bound-assigned 52:25",
                "bound-assigned 53:22"
            ]
        );
    }

    #[test]
    fn animating_a_size_is_hinted_where_a_layout_runs() {
        assert_eq!(
            found("size-animated"),
            [
                "size-animated 10:13",
                "size-animated 20:9",
                "size-animated 34:13",
                "size-animated 50:5",
                "size-animated 54:13"
            ]
        );
    }

    #[test]
    fn an_allow_on_a_component_covers_every_animated_size_inside_it() {
        assert_eq!(
            found_in(
                &fixtures().join("lint-size-animated-component"),
                "size-animated"
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_rotation_and_a_scale_are_flagged_and_an_origin_alone_is_not() {
        assert_eq!(
            found("transform-not-drawn"),
            ["transform-not-drawn 8:29", "transform-not-drawn 9:26"]
        );
        let text = printed("transform-not-drawn");
        assert!(
            text.contains("`transform-scale` is not drawn by the software renderer"),
            "{text}"
        );
    }

    #[test]
    fn a_backdrop_blur_is_flagged_and_an_allowed_one_is_not() {
        assert_eq!(
            found("backdrop-blur-not-drawn"),
            ["backdrop-blur-not-drawn 8:24"]
        );
        let text = printed("backdrop-blur-not-drawn");
        assert!(
            text.contains("`backdrop-blur` is not drawn by the software renderer"),
            "{text}"
        );
        assert!(text.contains("help: "), "{text}");
    }

    #[test]
    fn the_gpu_renderer_draws_a_backdrop_blur_so_the_lint_is_silent() {
        let dir = fixtures().join("lint-backdrop-blur-not-drawn");
        let lints = |gpu| {
            shell(&dir)
                .lint_for(gpu)
                .unwrap()
                .iter()
                .filter(|lint| lint.code == Some("backdrop-blur-not-drawn"))
                .count()
        };
        assert_eq!(lints(false), 1);
        assert_eq!(lints(true), 0);
    }

    #[test]
    fn the_gpu_renderer_draws_transforms_so_the_lint_is_silent() {
        let dir = fixtures().join("lint-transform-not-drawn");
        let lints = |gpu| {
            shell(&dir)
                .lint_for(gpu)
                .unwrap()
                .iter()
                .filter(|lint| lint.code == Some("transform-not-drawn"))
                .count()
        };
        assert_eq!(lints(false), 2);
        assert_eq!(lints(true), 0);
    }

    #[test]
    fn a_pure_call_with_constant_arguments_in_a_binding_that_reads_the_tick_is_flagged() {
        assert_eq!(
            found("call-per-frame"),
            [
                "call-per-frame 19:17",
                "call-per-frame 20:17",
                "call-per-frame 38:17"
            ]
        );
        let text = printed("call-per-frame");
        assert!(
            text.contains("`sway(…)` runs every frame with arguments that don't change"),
            "{text}"
        );
        assert!(
            text.contains("help: move it into a property of its own, which runs once"),
            "{text}"
        );
    }

    #[test]
    fn a_text_under_an_animated_transform_without_a_layer_is_flagged_by_the_gpu_check_only() {
        assert_eq!(
            found("text-transform-uncached"),
            [
                "text-transform-uncached 16:9",
                "text-transform-uncached 20:26",
                "text-transform-uncached 24:29",
                "text-transform-uncached 29:9",
                "text-transform-uncached 32:9"
            ]
        );
        let text = printed("text-transform-uncached");
        assert!(
            text.contains("this text is drawn again on every frame of its rotation"),
            "{text}"
        );
        assert!(text.contains("its scale"), "{text}");
        let dir = fixtures().join("lint-text-transform-uncached");
        let lints = shell(&dir).lint_for(false).unwrap();
        assert!(
            lints
                .iter()
                .all(|lint| lint.code != Some("text-transform-uncached"))
        );
    }

    #[test]
    fn an_invisible_element_that_sizes_its_parent_is_flagged() {
        assert_eq!(
            found("measure-while-hidden"),
            ["measure-while-hidden 11:13", "measure-while-hidden 30:5"]
        );
    }

    #[test]
    fn an_allow_that_names_no_rule_or_silences_nothing_is_flagged() {
        assert_eq!(
            found("allow-unused"),
            [
                "allow-unused 17:21",
                "allow-unused 19:15",
                "allow-unused 27:15"
            ]
        );
        let text = printed("allow-unused");
        assert!(text.contains("`no-such-rule` names no rule"), "{text}");
        assert!(
            text.contains("the allow of `for-long` silences nothing"),
            "{text}"
        );
    }

    #[test]
    fn an_allow_of_a_rule_the_gpu_renderer_skips_is_not_flagged_there() {
        let dir = fixtures().join("lint-allow-unused");
        let lints = |gpu| {
            shell(&dir)
                .lint_for(gpu)
                .unwrap()
                .iter()
                .filter(|lint| lint.code == Some("allow-unused"))
                .count()
        };
        assert_eq!(lints(false), 3);
        assert_eq!(lints(true), 2);
    }

    #[test]
    fn a_for_over_a_long_list_outside_a_list_view_is_hinted() {
        assert_eq!(found("for-long"), ["for-long 11:35", "for-long 25:66"]);
    }

    #[test]
    fn a_for_over_a_filtered_list_names_the_entries_lists_keeps() {
        let text = printed("for-long");
        assert!(
            text.contains("`for` builds a row for each entry of `Sample.items` that `Lists` keeps"),
            "{text}"
        );
    }

    #[test]
    fn a_rate_ask_that_a_shorter_read_in_its_scope_overrides_is_flagged() {
        assert_eq!(
            found("rate-overridden"),
            ["rate-overridden 12:40", "rate-overridden 18:18"]
        );
        let printed = printed("rate-overridden");
        assert!(
            printed.contains("`System.memory-every(3s)` has no effect"),
            "{printed}"
        );
    }

    #[test]
    fn restarting_a_timer_that_nothing_starts_is_flagged() {
        assert_eq!(
            found("timer-restarted-while-stopped"),
            [
                "timer-restarted-while-stopped 40:19",
                "timer-restarted-while-stopped 41:31"
            ]
        );
    }

    #[test]
    fn a_misspelt_list_field_is_flagged() {
        assert_eq!(
            found("list-field-unknown"),
            ["list-field-unknown 11:28", "list-field-unknown 13:28"]
        );
        let text = printed("list-field-unknown");
        assert!(
            text.contains("`di` is not a field of `NetworkDevice`"),
            "{text}"
        );
        assert!(text.contains("help: use one of `"), "{text}");
    }

    #[test]
    fn literals_an_action_refuses_are_flagged() {
        assert_eq!(
            found("action-argument-refused"),
            ["action-argument-refused 13:27"]
        );
        let text = printed("action-argument-refused");
        assert!(
            text.contains("`Notifications.dismiss` refuses these arguments"),
            "{text}"
        );
        let lints = all_in(&fixtures().join("lint-action-argument-refused"));
        let label = lints
            .iter()
            .find(|lint| lint.code == Some("action-argument-refused"))
            .and_then(|lint| lint.labels.first())
            .map(|label| label.text.as_str());
        assert_eq!(
            label,
            Some("`dismiss` argument 1 (`notification-id`) is a number, not a valid `int`")
        );
    }

    #[test]
    fn a_focus_scope_over_areas_is_flagged() {
        assert_eq!(
            found("focus-scope-over-areas"),
            ["focus-scope-over-areas 9:5", "focus-scope-over-areas 16:5"]
        );
    }

    #[test]
    fn a_literal_pattern_that_does_not_compile_is_flagged() {
        assert_eq!(
            found("list-pattern-invalid"),
            ["list-pattern-invalid 11:74"]
        );
        let text = printed("list-pattern-invalid");
        assert!(
            text.contains("the pattern `(foot` doesn't compile"),
            "{text}"
        );
        let lints = all_in(&fixtures().join("lint-list-pattern-invalid"));
        let lint = lints
            .iter()
            .find(|lint| lint.code == Some("list-pattern-invalid"))
            .unwrap();
        assert_eq!(lint.notes, ["found open group without closing ')'"]);
        assert_eq!(lint.labels.len(), 1);
    }

    #[test]
    fn a_reveal_edge_on_a_window_with_no_edge_is_flagged() {
        assert_eq!(
            found("reveal-edge-without-edge"),
            [
                "reveal-edge-without-edge 22:18",
                "reveal-edge-without-edge 28:18",
                "reveal-edge-without-edge 33:18"
            ]
        );
    }

    #[test]
    fn a_lock_window_with_a_translucent_background_is_flagged() {
        assert_eq!(
            found("lock-transparent"),
            ["lock-transparent 13:17", "lock-transparent 17:17"]
        );
    }

    #[test]
    fn a_component_of_the_config_named_lock_window_is_not_the_library_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("shell.slint"),
            "import { LayerWindow } from \"@atria/lib.slint\";\n\
             component LockWindow inherits LayerWindow { background: #20202080; }\n\
             export component Mine inherits LockWindow { }\n",
        )
        .unwrap();
        assert_eq!(
            found_in(dir.path(), "lock-transparent"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_shown_while_that_reads_a_watched_property_no_logic_window_reads_is_flagged() {
        assert_eq!(
            found("shown-while-reads-watched"),
            ["shown-while-reads-watched 21:18"]
        );
    }

    #[test]
    fn a_shown_while_on_a_window_that_starts_shown_is_flagged() {
        assert_eq!(
            found("shown-while-starts-shown"),
            [
                "shown-while-starts-shown 18:18",
                "shown-while-starts-shown 22:18",
                "shown-while-starts-shown 26:5"
            ]
        );
    }

    #[test]
    fn a_handler_that_replaces_a_secret_fields_own_is_flagged() {
        assert_eq!(
            found("secret-field-handler-replaced"),
            [
                "secret-field-handler-replaced 11:9",
                "secret-field-handler-replaced 12:9",
                "secret-field-handler-replaced 18:9"
            ]
        );
    }

    #[test]
    fn a_handler_that_replaces_a_click_areas_own_is_flagged() {
        assert_eq!(
            found("click-area-handler-replaced"),
            [
                "click-area-handler-replaced 12:9",
                "click-area-handler-replaced 13:9",
                "click-area-handler-replaced 19:9"
            ]
        );
    }
}
