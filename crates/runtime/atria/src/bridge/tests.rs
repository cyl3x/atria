//! Tests of the bridge's windows: the settings conversion, the IPC handlers, and the requests a
//! window's code makes of the runtime.

use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use atria_core::Place;
use atria_framework::{Settings, ShellWindow};
use atria_ipc::{ErrorCode, Handler, Parameter, Refusal};
use i_slint_core::properties::ChangeTracker;
use slint::{Brush, Color, Model as _};
use slint_interpreter::Value;

use super::handlers::{arguments, text};
use super::placement::duration;
use super::{Context, Kind, Window};
use crate::commands::{Command, Commands};
use crate::library::Library;
use crate::registry::Registry;
use crate::services::Services;

thread_local! {
    /// The services thread of this test thread's windows, which no service runs on.
    static THREAD: ServicesThread = ServicesThread::start().unwrap();
}

/// A window of `source`'s component `Shown`, its context naming `library` the library's
/// globals, and the queue its requests go to.
fn shown_with_queue(
    source: &str,
    library: Vec<&'static str>,
) -> (Window, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    built(source, "Shown", library, None)
}

/// The window of `source`'s component `name`, made as the runtime makes it, with the queue its
/// requests go to.
pub(crate) fn named(
    source: &str,
    name: &str,
) -> (Window, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    built(source, name, Vec::new(), None)
}

/// A window of `source`'s component `Shown` whose `State` and `Saved` are `shared`'s.
pub(crate) fn sharing(source: &str, shared: &crate::shared::Shared) -> Window {
    built(source, "Shown", Vec::new(), Some(shared.clone())).0
}

fn built(
    source: &str,
    name: &str,
    library: Vec<&'static str>,
    shared: Option<crate::shared::Shared>,
) -> (Window, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    crate::services::tests::testing_backend();
    let (commands, queue) = Commands::new();
    let registry = Rc::new(Registry::default());
    let services = THREAD
        .with(|thread| Services::new(Rc::clone(&registry), thread.services(), commands.clone()));
    let definition = crate::config::compile_source(source, &Rc::new(Library::new([])))
        .unwrap_or_else(|errors| panic!("{errors:?}"))
        .windows
        .into_iter()
        .find(|window| window.name() == name)
        .unwrap_or_else(|| panic!("no component {name}"));
    let context = Rc::new(Context {
        commands,
        events: ["audio-sink-changed".to_owned()].into(),
        services,
        library,
        deferrals: crate::deferrals::Deferrals::default(),
        shared,
        config_dir: "/config".into(),
    });
    (Kind::new(definition, context).build().unwrap(), queue)
}

/// A window of `source`'s component `Shown`.
pub(crate) fn window(source: &str) -> Window {
    shown_with_queue(source, Vec::new()).0
}

pub(crate) fn window_with(source: &str, library: Vec<&'static str>) -> Window {
    shown_with_queue(source, library).0
}

/// Loads `text` as settings.toml.
fn settings(text: &str) -> Settings {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    std::fs::write(&path, text).unwrap();
    Settings::load(&path).unwrap()
}

/// What `window` finds wrong in `settings`, as (position, message).
fn apply(window: &dyn ShellWindow, settings: &Settings) -> Vec<(Option<Place>, String)> {
    window
        .set_settings(settings, Path::new("settings.toml"))
        .into_iter()
        .inspect(crate::check::assert_worded)
        .map(|problem| (problem.primary.and_then(|span| span.place), problem.message))
        .collect()
}

mod settings {
    use super::*;

    const CONFIG: &str = r#"
        import { LayerWindow } from "@atria/lib.slint";
        export enum Density { compact, comfortable }
        export struct Rule { app-id: string, glyph: string, size: int }
        export global Settings {
            in property <string> title: "default";
            in property <int> count: 1;
            in property <color> highlight: #ffffff;
            in property <Density> density;
            in property <[string]> items;
            in property <[Rule]> rules;
            in property <TextHorizontalAlignment> align;
        }
        export component Shown inherits LayerWindow {
            out property <string> shown: Settings.title + "/" + Settings.count + "/" + (Settings.density == Density.comfortable ? "comfortable" : "compact") + "/" + Settings.items.length;
            out property <color> colour: Settings.highlight;
        }
    "#;

    #[test]
    fn placement_properties_bound_to_settings_take_the_settings_file_value() {
        let window = window(
            r#"
            import { LayerWindow } from "@atria/lib.slint";
            export global Settings {
                in property <duration> linger: 300ms;
                in property <duration> hide-after: 0ms;
                in property <bool> per-output;
                in property <bool> on-request;
                in property <bool> keys;
            }
            export component Shown inherits LayerWindow {
                linger: Settings.linger;
                hide-after: Settings.hide-after;
                per-output: Settings.per-output;
                starts-hidden: Settings.on-request;
                key-navigation: Settings.keys;
            }
            "#,
        );
        assert_eq!(window.placement().linger, Duration::from_millis(300));
        let problems = apply(
            &window,
            &settings(
                "linger = 150\nhide-after = 2000\nper-output = true\non-request = true\nkeys = true\n",
            ),
        );
        assert_eq!(problems, []);
        let placement = window.placement();
        assert_eq!(placement.linger, Duration::from_millis(150));
        assert_eq!(placement.hide_after, Duration::from_secs(2));
        assert!(placement.per_output);
        assert!(placement.starts_hidden);
        // what key navigation reads, before anything else runs the handlers
        ChangeTracker::run_change_handlers();
        assert_eq!(
            window
                .instance()
                .get_global_property("Placement", "key-navigation")
                .unwrap(),
            Value::Bool(true)
        );
    }

    #[test]
    fn shell_names_the_config_directory() {
        let window = window(CONFIG);
        assert_eq!(
            window
                .instance()
                .get_global_property("Shell", "config-dir")
                .unwrap(),
            Value::String("/config".into())
        );
    }

    #[test]
    fn settings_fill_the_configs_settings_global() {
        let window = window(CONFIG);
        let problems = apply(
            &window,
            &settings(
                "title = \"set\"\ncount = 3\nhighlight = \"#010203\"\ndensity = \"comfortable\"\nitems = [\"a\", \"b\"]\n",
            ),
        );
        assert_eq!(problems, []);
        assert_eq!(
            window.instance().get_property("shown").unwrap(),
            Value::String("set/3/comfortable/2".into())
        );
        assert_eq!(
            window.instance().get_property("colour").unwrap(),
            Value::Brush(Brush::SolidColor(Color::from_rgb_u8(1, 2, 3)))
        );
    }

    #[test]
    fn wrong_and_unknown_settings_are_reported_where_they_are() {
        let window = window(CONFIG);
        let problems = apply(
            &window,
            &settings("title = \"fine\"\ncount = \"three\"\ncolour = \"#ffffff\"\n"),
        );
        let found: Vec<_> = problems
            .iter()
            .map(|(position, message)| (position.map(|position| position.line), message.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                (Some(3), "`Settings` has no property `colour`"),
                (Some(2), "`count` expects a whole number")
            ]
        );
    }

    #[test]
    fn the_settings_global_never_sees_the_runtimes_key() {
        let window = window(CONFIG);
        let problems = apply(
            &window,
            &settings("title = \"fine\"\n[atria.lock.methods.password]\n"),
        );
        assert_eq!(problems, []);
    }

    #[test]
    fn an_unknown_key_under_atria_is_reported_with_the_known_ones() {
        let window = window(CONFIG);
        let problems = apply(&window, &settings("[atria.lok.methods]\n"));
        let found: Vec<_> = problems
            .iter()
            .map(|(_, message)| message.as_str())
            .collect();
        assert_eq!(found, ["`atria.lok` is not a runtime setting"]);
        assert!(problems[0].0.is_some());
        let problems = window.set_settings(&settings("[atria.lok.methods]\n"), Path::new("s.toml"));
        assert_eq!(problems[0].notes, ["the runtime reads lock, sketch"]);
    }

    #[test]
    fn an_old_lock_methods_table_is_reported_as_moved() {
        let window = window(CONFIG);
        let problems = apply(&window, &settings("[lock.methods.password]\n"));
        let found: Vec<_> = problems
            .iter()
            .map(|(position, message)| (position.map(|position| position.line), message.as_str()))
            .collect();
        assert_eq!(found, [(Some(1), "`lock.methods` belongs under `[atria]`")]);
        let problems =
            window.set_settings(&settings("[lock.methods.password]\n"), Path::new("s.toml"));
        assert_eq!(
            problems[0].help.as_deref(),
            Some("move it to `[atria.lock.methods]`")
        );
    }

    #[test]
    fn a_theme_table_is_an_ordinary_setting() {
        let window = shown(
            &CONFIG
                .replace(
                    "in property <int> count: 1;",
                    "in property <int> count: 1;\n in property <Theme> theme;",
                )
                .replace(
                    "export global Settings",
                    "export struct Theme { accent: color, radius: float }\n export global Settings",
                ),
        );
        let problems = apply(
            &window,
            &settings("title = \"set\"\n[theme]\naccent = \"#010203\"\nradius = 4\n"),
        );
        assert_eq!(problems, []);
        let Value::Struct(theme) = global(&window, "theme") else {
            panic!("not a struct");
        };
        assert_eq!(
            theme.get_field("accent"),
            Some(&Value::Brush(Brush::SolidColor(Color::from_rgb_u8(
                1, 2, 3
            ))))
        );
        assert_eq!(theme.get_field("radius"), Some(&Value::Number(4.0)));
        assert_eq!(global(&window, "title"), Value::String("set".into()));
    }

    const THEMED: &str = r#"
        import { LayerWindow } from "@atria/lib.slint";
        export struct ThemeValues {
            background: color, accent: color,
            font-family: string,
            font-size: float, radius: float, spacing: float,
            animation-duration: duration,
        }
        export global Settings {
            in property <ThemeValues> theme: {
                background: #101010, accent: #83a598, font-family: "Sans",
                font-size: 9, radius: 9, spacing: 6, animation-duration: 120ms,
            };
        }
        export component Shown inherits LayerWindow {}
    "#;

    fn theme_field(window: &Window, field: &str) -> Value {
        let Value::Struct(theme) = global(window, "theme") else {
            panic!("not a struct");
        };
        theme.get_field(field).cloned().unwrap()
    }

    #[test]
    fn a_theme_table_fills_the_example_shells_theme_values_field_by_field() {
        let window = shown(THEMED);
        let problems = apply(
            &window,
            &settings(
                "[theme]\naccent = \"#010203\"\nfont-size = 11\nradius = 4.5\nanimation-duration = 200\n",
            ),
        );
        assert_eq!(problems, []);
        assert_eq!(
            theme_field(&window, "accent"),
            Value::Brush(Brush::SolidColor(Color::from_rgb_u8(1, 2, 3)))
        );
        assert_eq!(theme_field(&window, "font-size"), Value::Number(11.0));
        assert_eq!(theme_field(&window, "radius"), Value::Number(4.5));
        assert_eq!(
            theme_field(&window, "animation-duration"),
            Value::Number(200.0)
        );
        // not in the table: the default stays
        assert_eq!(theme_field(&window, "spacing"), Value::Number(6.0));
        assert_eq!(
            theme_field(&window, "font-family"),
            Value::String("Sans".into())
        );
        assert_eq!(
            theme_field(&window, "background"),
            Value::Brush(Brush::SolidColor(Color::from_rgb_u8(0x10, 0x10, 0x10)))
        );
    }

    #[test]
    fn a_table_with_a_wrong_field_applies_the_others_and_names_the_field() {
        let window = shown(THEMED);
        let problems = apply(
            &window,
            &settings(
                "[theme]\nacent = \"#010203\"\nradius = \"round\"\nspacing = 2\nfont-size = 12\n",
            ),
        );
        let found: Vec<_> = problems
            .iter()
            .map(|(position, message)| (position.map(|position| position.line), message.as_str()))
            .collect();
        assert_eq!(
            found,
            [
                (Some(1), "`theme` has no field `acent`"),
                (Some(1), "`theme.radius` expects a number"),
            ]
        );
        assert_eq!(theme_field(&window, "spacing"), Value::Number(2.0));
        assert_eq!(theme_field(&window, "font-size"), Value::Number(12.0));
        assert_eq!(theme_field(&window, "radius"), Value::Number(9.0));
    }

    #[test]
    fn an_array_with_a_wrong_row_applies_none_of_it() {
        let window = shown(CONFIG);
        let problems = apply(
            &window,
            &settings("[[rules]]\napp-id = \"foot\"\n[[rules]]\nbogus = 1\n"),
        );
        let messages: Vec<_> = problems
            .iter()
            .map(|(_, message)| message.as_str())
            .collect();
        assert_eq!(
            messages,
            ["`rules` expects an array, each a table of the struct's fields"]
        );
        let Value::Model(rules) = global(&window, "rules") else {
            panic!("not a model");
        };
        assert_eq!(rules.row_count(), 0);
    }

    fn shown(source: &str) -> Window {
        window(source)
    }

    fn global(window: &Window, property: &str) -> Value {
        window
            .instance()
            .get_global_property("Settings", property)
            .unwrap()
    }

    #[test]
    fn a_value_outside_an_enumeration_is_reported_and_keeps_the_default() {
        let window = shown(CONFIG);
        let problems = apply(
            &window,
            &settings("density = \"bogus\"\nalign = \"middle\"\n"),
        );
        let messages: Vec<_> = problems
            .iter()
            .map(|(_, message)| message.as_str())
            .collect();
        assert_eq!(
            messages,
            [
                "`align` expects one of start, end, left, center, right",
                "`density` expects one of compact, comfortable"
            ]
        );
        assert_eq!(
            global(&window, "density"),
            Value::EnumerationValue("Density".into(), "compact".into())
        );
    }

    #[test]
    fn tables_fill_an_array_of_structs_that_starts_empty() {
        let window = shown(CONFIG);
        let problems = apply(
            &window,
            &settings(
                "[[rules]]\napp_id = \"foot\"\nglyph = \"t\"\n[[rules]]\napp-id = \"firefox\"\nsize = 2\n",
            ),
        );
        assert_eq!(problems, []);
        let Value::Model(rules) = global(&window, "rules") else {
            panic!("not a model");
        };
        let fields: Vec<_> = rules
            .iter()
            .map(|rule| {
                let Value::Struct(rule) = rule else {
                    panic!("not a struct");
                };
                (
                    rule.get_field("app-id").cloned(),
                    rule.get_field("glyph").cloned(),
                    rule.get_field("size").cloned(),
                )
            })
            .collect();
        assert_eq!(
            fields,
            [
                (
                    Some(Value::String("foot".into())),
                    Some(Value::String("t".into())),
                    Some(Value::Number(0.0))
                ),
                (
                    Some(Value::String("firefox".into())),
                    Some(Value::String("".into())),
                    Some(Value::Number(2.0))
                ),
            ]
        );
    }

    #[test]
    fn a_key_removed_from_the_file_goes_back_to_its_default() {
        let window = shown(CONFIG);
        assert_eq!(
            apply(&window, &settings("title = \"set\"\ncount = 3\n")),
            []
        );
        assert_eq!(global(&window, "title"), Value::String("set".into()));
        assert_eq!(apply(&window, &settings("count = \"three\"\n")).len(), 1);
        assert_eq!(global(&window, "title"), Value::String("default".into()));
        assert_eq!(global(&window, "count"), Value::Number(1.0));
    }

    const GLOBALS: &str = r#"
        import { LayerWindow } from "@atria/lib.slint";
        export global Settings { in property <string> title: "default"; in property <int> theme: 1; }
        export global Theme {
            in property <color> background: #101010;
            in property <length> radius: 9pt;
            in property <duration> fade: 120ms;
            in-out property <string> family: "Sans";
            out property <int> derived: 3;
        }
        export global BarLayout { in property <int> height: 20; }
        export global State { in property <int> count; }
        export global Saved { in property <int> kept; }
        export global Feed { in property <string> script; }
        export component Shown inherits LayerWindow {}
    "#;

    fn of(window: &Window, global: &str, property: &str) -> Value {
        window
            .instance()
            .get_global_property(global, property)
            .unwrap()
    }

    fn with_library(source: &str) -> Window {
        window_with(source, crate::library::RUNTIME_GLOBALS.to_vec())
    }

    #[test]
    fn a_table_fills_the_exported_global_of_its_name() {
        let window = themed();
        let problems = apply(
            &window,
            &settings("[theme]\nbackground = \"#010203\"\n[bar-layout]\nheight = 30\n"),
        );
        assert_eq!(problems, []);
        assert_eq!(of(&window, "BarLayout", "height"), Value::Number(30.0));
        assert_eq!(
            of(&window, "Theme", "background"),
            Value::Brush(Brush::SolidColor(Color::from_rgb_u8(1, 2, 3)))
        );
    }

    #[test]
    fn a_table_matching_a_settings_property_still_fills_it() {
        let window = with_library(
            &GLOBALS
                .replace("in property <int> theme: 1;", "in property <Pair> theme;")
                .replace(
                    "export global Settings",
                    "export struct Pair { a: int }\n export global Settings",
                ),
        );
        let problems = apply(&window, &settings("[theme]\na = 5\n"));
        assert_eq!(problems, []);
        let Value::Struct(theme) = of(&window, "Settings", "theme") else {
            panic!("not a struct");
        };
        assert_eq!(theme.get_field("a"), Some(&Value::Number(5.0)));
    }

    fn themed() -> Window {
        with_library(&GLOBALS.replace("in property <int> theme: 1;", ""))
    }

    #[test]
    fn a_table_fills_a_global_property_by_property() {
        let window = themed();
        let problems = apply(
            &window,
            &settings("[theme]\nbackground = \"#010203\"\nfamily = \"Serif\"\nradius = 6\n"),
        );
        assert_eq!(problems, []);
        assert_eq!(
            of(&window, "Theme", "background"),
            Value::Brush(Brush::SolidColor(Color::from_rgb_u8(1, 2, 3)))
        );
        assert_eq!(
            of(&window, "Theme", "family"),
            Value::String("Serif".into())
        );
        // not in the table: the default stays
        assert_eq!(of(&window, "Theme", "fade"), Value::Number(120.0));
    }

    #[test]
    fn the_runtimes_globals_are_skipped_and_logged() {
        let window = themed();
        let problems = apply(
            &window,
            &settings(
                "[shell]\nx = 1\n[state]\ncount = 4\n[saved]\nkept = 4\n[feed]\nscript = \"x\"\n",
            ),
        );
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(problems.iter().all(|(position, _)| position.is_some()));
        assert_eq!(of(&window, "State", "count"), Value::Number(0.0));
        assert_eq!(of(&window, "Saved", "kept"), Value::Number(0.0));
        assert_eq!(of(&window, "Feed", "script"), Value::String("".into()));
    }

    #[test]
    fn an_out_property_and_an_unknown_key_are_skipped_and_logged() {
        let window = themed();
        let problems = apply(
            &window,
            &settings("[theme]\nderived = 9\nbogus = 1\nfamily = \"x\"\n"),
        );
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert_eq!(problems[0].1, "`theme.bogus` names no property of `Theme`");
        assert!(
            problems[1].1.contains("fills `Theme.derived`"),
            "{problems:?}"
        );
        assert_eq!(of(&window, "Theme", "derived"), Value::Number(3.0));
        assert_eq!(of(&window, "Theme", "family"), Value::String("x".into()));
    }

    #[test]
    fn lengths_and_durations_take_numbers_and_units() {
        let window = themed();
        let fill = |text: &str| {
            let problems = apply(&window, &settings(text));
            assert_eq!(problems, [], "{text}");
        };
        fill("[theme]\nradius = 9\n");
        assert_eq!(of(&window, "Theme", "radius"), Value::Number(12.0));
        fill("[theme]\nradius = \"12px\"\n");
        assert_eq!(of(&window, "Theme", "radius"), Value::Number(12.0));
        fill("[theme]\nradius = \"6pt\"\n");
        assert_eq!(of(&window, "Theme", "radius"), Value::Number(8.0));
        fill("[theme]\nfade = 200\n");
        assert_eq!(of(&window, "Theme", "fade"), Value::Number(200.0));
        fill("[theme]\nfade = \"1.5s\"\n");
        assert_eq!(of(&window, "Theme", "fade"), Value::Number(1500.0));
        fill("[theme]\nfade = \"90ms\"\n");
        assert_eq!(of(&window, "Theme", "fade"), Value::Number(90.0));
        let problems = apply(
            &window,
            &settings("[theme]\nfade = \"soon\"\nradius = \"9em\"\n"),
        );
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[test]
    fn a_key_removed_from_a_table_goes_back_to_the_globals_default() {
        let window = themed();
        assert_eq!(
            apply(
                &window,
                &settings("[theme]\nfamily = \"Serif\"\nfade = 5\n")
            ),
            []
        );
        assert_eq!(
            of(&window, "Theme", "family"),
            Value::String("Serif".into())
        );
        assert_eq!(apply(&window, &settings("[theme]\nfade = 7\n")), []);
        assert_eq!(of(&window, "Theme", "family"), Value::String("Sans".into()));
        assert_eq!(of(&window, "Theme", "fade"), Value::Number(7.0));
        assert_eq!(apply(&window, &settings("")), []);
        assert_eq!(of(&window, "Theme", "fade"), Value::Number(120.0));
    }

    #[test]
    fn a_table_naming_a_global_that_is_not_exported_says_so() {
        let window = themed();
        let problems = apply(&window, &settings("[bar]\nheight = 3\n"));
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].1, "the table `bar` fills nothing");
        let found = window.set_settings(&settings("[bar]\nheight = 3\n"), Path::new("s.toml"));
        assert_eq!(
            found[0].notes,
            ["`Settings` has no property `bar`, and shell.slint exports no global `Bar`"]
        );
        assert_eq!(
            found[0].help.as_deref(),
            Some("export a global `Bar` from shell.slint, or declare `bar` in `Settings`")
        );
    }

    #[test]
    fn a_table_without_a_settings_global_and_a_plain_value_say_what_to_export() {
        let window = window(
            "import { LayerWindow } from \"@atria/lib.slint\";\nexport component Shown inherits LayerWindow {}\n",
        );
        let found = window.set_settings(&settings("a = 1\n[bar]\nx = 1\n"), Path::new("s.toml"));
        let [plain, table] = found.as_slice() else {
            panic!("{found:?}");
        };
        assert_eq!(plain.message, "shell.slint exports no `Settings` global");
        assert_eq!(
            plain.help.as_deref(),
            Some("export a `Settings` global from shell.slint")
        );
        assert_eq!(table.message, "the table `bar` fills nothing");
        assert_eq!(table.notes, ["shell.slint exports no global `Bar`"]);
        assert_eq!(
            table.help.as_deref(),
            Some("export a global `Bar` from shell.slint")
        );
    }

    #[test]
    fn settings_without_a_settings_global_are_reported_once() {
        let window = window(
            "import { LayerWindow } from \"@atria/lib.slint\";\nexport component Shown inherits LayerWindow {}\n",
        );
        let problems = apply(&window, &settings("a = 1\nb = 2\n"));
        assert_eq!(problems.len(), 1);
    }

    #[test]
    fn a_settings_default_that_is_an_expression_keeps_following_it() {
        let window = shown(
            r#"
            import { LayerWindow } from "@atria/lib.slint";
            export global Settings {
                in property <int> base: 2;
                in property <int> twice: base * 2;
            }
            export component Shown inherits LayerWindow {}
            "#,
        );
        assert_eq!(apply(&window, &settings("base = 5\n")), []);
        assert_eq!(global(&window, "twice"), Value::Number(10.0));
        assert_eq!(apply(&window, &settings("")), []);
        assert_eq!(
            global(&window, "base"),
            Value::Number(2.0),
            "back to its default"
        );
        window
            .instance()
            .set_global_property("Settings", "base", Value::Number(7.0))
            .unwrap();
        assert_eq!(
            global(&window, "twice"),
            Value::Number(14.0),
            "a property no file set keeps its binding"
        );
    }
}

mod blur_areas {
    use atria_wayland::{BlurRegion, Rect};

    use slint::ComponentHandle as _;

    use super::*;
    use crate::areas::{self, Kinds, Wanted};

    /// The regions of the `BlurArea`s in `body`, inside a 200x100 window.
    fn found(body: &str) -> Vec<BlurRegion> {
        let window = window(&format!(
            r#"
            import {{ BlurArea, LayerWindow }} from "@atria/lib.slint";
            component Card inherits BlurArea {{ width: 20px; height: 10px; }}
            export component Shown inherits LayerWindow {{
                in-out property <bool> on: true;
                {body}
            }}
            "#
        ));
        window
            .instance()
            .window()
            .set_size(slint::LogicalSize::new(200.0, 100.0));
        areas::find(
            window.instance().window(),
            Wanted {
                blur: true,
                input: false,
            },
            &mut Kinds::default(),
        )
        .blur
    }

    const fn region(x: i32, y: i32, width: u32, height: u32, radii: [u32; 4]) -> BlurRegion {
        BlurRegion {
            rect: Rect {
                x,
                y,
                width,
                height,
            },
            radii,
        }
    }

    #[test]
    fn an_area_is_found_with_its_geometry_and_radius() {
        assert_eq!(
            found("BlurArea { x: 10px; y: 4px; width: 80px; height: 30px; border-radius: 12px; }"),
            [region(10, 4, 80, 30, [12; 4])]
        );
    }

    #[test]
    fn each_corner_has_its_radius() {
        assert_eq!(
            found(
                "BlurArea { x: 0px; y: 0px; width: 80px; height: 30px; border-top-left-radius: 2px; border-top-right-radius: 4px; border-bottom-right-radius: 6px; border-bottom-left-radius: 8px; }"
            ),
            [region(0, 0, 80, 30, [2, 4, 6, 8])]
        );
    }

    #[test]
    fn a_nested_area_is_in_window_coordinates() {
        assert_eq!(
            found(
                "Rectangle { x: 30px; y: 20px; width: 100px; height: 60px; Rectangle { x: 5px; y: 6px; width: 50px; height: 40px; BlurArea { x: 1px; y: 2px; width: 10px; height: 10px; } } }"
            ),
            [region(36, 28, 10, 10, [0; 4])]
        );
    }

    #[test]
    fn an_element_that_inherits_the_area_is_found_and_a_rectangle_is_not() {
        assert_eq!(
            found(
                "Card { x: 7px; y: 0px; } Rectangle { x: 0px; y: 0px; width: 9px; height: 9px; border-radius: 3px; }"
            ),
            [region(7, 0, 20, 10, [0; 4])]
        );
    }

    #[test]
    fn a_clipping_ancestor_cuts_the_area_and_squares_the_corners_it_reached() {
        assert_eq!(
            found(
                "Rectangle { clip: true; x: 0px; y: 0px; width: 50px; height: 20px; BlurArea { x: 0px; y: 0px; width: 80px; height: 30px; border-radius: 8px; } }"
            ),
            [region(0, 0, 50, 20, [8, 0, 0, 0])]
        );
    }

    #[test]
    fn a_scrolled_flickable_shows_the_part_in_view() {
        assert_eq!(
            found(
                "Flickable { x: 0px; y: 0px; width: 100px; height: 40px; viewport-height: 200px; viewport-y: -30px; BlurArea { x: 0px; y: 20px; width: 60px; height: 30px; } }"
            ),
            [region(0, 0, 60, 20, [0; 4])]
        );
    }

    #[test]
    fn an_area_scrolled_out_of_view_is_dropped() {
        assert_eq!(
            found(
                "Flickable { x: 0px; y: 0px; width: 100px; height: 40px; viewport-height: 200px; viewport-y: -100px; BlurArea { x: 0px; y: 20px; width: 60px; height: 30px; } }"
            ),
            []
        );
    }

    #[test]
    fn an_area_that_is_not_visible_or_in_a_hidden_parent_is_dropped() {
        assert_eq!(
            found(
                "BlurArea { x: 0px; y: 0px; width: 10px; height: 10px; visible: false; } Rectangle { visible: false; BlurArea { x: 0px; y: 0px; width: 10px; height: 10px; } } BlurArea { x: 50px; y: 0px; width: 10px; height: 10px; visible: root.on; }"
            ),
            [region(50, 0, 10, 10, [0; 4])]
        );
    }

    #[test]
    fn areas_in_if_and_for_follow_their_condition_and_rows() {
        assert_eq!(
            found(
                "if root.on: BlurArea { x: 0px; y: 0px; width: 10px; height: 10px; } for index in 2: BlurArea { x: 20px + index * 30px; y: 0px; width: 10px; height: 10px; } if !root.on: BlurArea { x: 150px; y: 0px; width: 10px; height: 10px; }"
            ),
            [
                region(0, 0, 10, 10, [0; 4]),
                region(20, 0, 10, 10, [0; 4]),
                region(50, 0, 10, 10, [0; 4])
            ]
        );
    }

    #[test]
    fn an_area_beyond_the_window_is_clamped_to_it() {
        assert_eq!(
            found(
                "BlurArea { x: -10px; y: -4px; width: 50px; height: 30px; border-radius: 6px; } BlurArea { x: 180px; y: 90px; width: 50px; height: 30px; border-radius: 6px; } BlurArea { x: 300px; y: 0px; width: 10px; height: 10px; }"
            ),
            [
                region(0, 0, 40, 26, [0, 0, 6, 0]),
                region(180, 90, 20, 10, [6, 0, 0, 0]),
            ]
        );
    }

    #[test]
    fn an_area_is_found_once_whatever_it_draws() {
        for style in [
            "",
            "background: red;",
            "border-width: 2px; border-color: blue;",
            "border-radius: 4px; background: red;",
            "clip: true;",
            "drop-shadow-blur: 4px; drop-shadow-color: black;",
            "opacity: 0.5; background: red;",
        ] {
            assert_eq!(
                found(&format!(
                    "BlurArea {{ x: 3px; y: 4px; width: 20px; height: 10px; {style} }}"
                ))
                .len(),
                1,
                "{style}"
            );
        }
    }

    #[test]
    fn only_a_window_with_an_area_has_the_hook() {
        let with = |body: &str| {
            window(&format!(
                r#"
                import {{ BlurArea, LayerWindow }} from "@atria/lib.slint";
                component Card inherits BlurArea {{ }}
                component Row inherits Rectangle {{ Card {{ }} }}
                export component Shown inherits LayerWindow {{ in-out property <bool> on: true; {body} }}
                "#
            ))
            .wanted
            .blur
        };
        assert!(!with("Rectangle { }"));
        assert!(with("BlurArea { }"));
        assert!(with("Row { }"));
        assert!(with("if root.on: Card { }"));
    }
}

mod input_regions {
    use atria_wayland::Rect;
    use slint::ComponentHandle as _;

    use super::*;
    use crate::areas::{self, Kinds, Wanted};
    use atria_framework::Input;

    use crate::bridge::{set_global, takes_input_regions};

    fn window_of(body: &str, pointer: &str) -> Window {
        let window = window(&format!(
            r#"
            import {{ InputRegion, BlurArea, LayerWindow, PointerInput }} from "@atria/lib.slint";
            export component Shown inherits LayerWindow {{
                pointer-input: PointerInput.{pointer};
                {body}
            }}
            "#
        ));
        window
            .instance()
            .window()
            .set_size(slint::LogicalSize::new(200.0, 100.0));
        window
    }

    fn found(body: &str) -> Vec<Rect> {
        areas::find(
            window_of(body, "regions").instance().window(),
            Wanted {
                blur: false,
                input: true,
            },
            &mut Kinds::default(),
        )
        .input
    }

    const fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn a_nested_region_is_in_window_coordinates_and_a_blur_area_is_not_one() {
        assert_eq!(
            found(
                "Rectangle { x: 30px; y: 20px; width: 100px; height: 60px; InputRegion { x: 5px; y: 6px; width: 10px; height: 12px; } BlurArea { width: 3px; height: 3px; } }"
            ),
            [rect(35, 26, 10, 12)]
        );
    }

    #[test]
    fn a_region_follows_its_clips_visibility_and_the_window() {
        assert_eq!(
            found(
                "Rectangle { clip: true; x: 0px; y: 0px; width: 50px; height: 20px; InputRegion { x: 10px; y: 0px; width: 80px; height: 30px; } } InputRegion { x: 0px; y: 40px; width: 10px; height: 10px; visible: false; } InputRegion { x: 190px; y: 90px; width: 40px; height: 40px; } InputRegion { x: 400px; y: 0px; width: 10px; height: 10px; }"
            ),
            [rect(10, 0, 40, 20), rect(190, 90, 10, 10)]
        );
    }

    #[test]
    fn a_region_found_again_after_frames_follows_the_tree_that_comes_and_goes() {
        let window = window_of(
            "in-out property <bool> on: false; \
             if root.on: InputRegion { x: 10px; y: 0px; width: 20px; height: 10px; } \
             if !root.on: Rectangle { x: 10px; y: 0px; width: 20px; height: 10px; } \
             for row in root.on ? 2 : 0: InputRegion { x: 50px; y: row * 20px; width: 5px; height: 5px; }",
            "regions",
        );
        let mut kinds = Kinds::default();
        let mut now = |on: bool| {
            window
                .instance()
                .set_property("on", Value::Bool(on))
                .unwrap();
            areas::find(
                window.instance().window(),
                Wanted {
                    blur: false,
                    input: true,
                },
                &mut kinds,
            )
            .input
        };
        let appeared = [rect(10, 0, 20, 10), rect(50, 0, 5, 5), rect(50, 20, 5, 5)];
        for _ in 0..3 {
            assert_eq!(now(false), []);
        }
        assert_eq!(now(true), appeared);
        assert_eq!(now(true), appeared);
        assert_eq!(now(false), []);
        assert_eq!(now(true), appeared);
        assert_eq!(now(false), []);
    }

    #[test]
    fn a_region_in_a_scrolled_flickable_is_the_part_in_view() {
        assert_eq!(
            found(
                "Flickable { x: 0px; y: 0px; width: 100px; height: 40px; viewport-height: 200px; viewport-y: -30px; InputRegion { x: 0px; y: 20px; width: 60px; height: 30px; } }"
            ),
            [rect(0, 0, 60, 20)]
        );
    }

    #[test]
    fn the_window_asks_for_its_regions_only_with_pointer_input_regions() {
        for (pointer, input) in [
            ("all", Input::All),
            ("none", Input::None),
            ("regions", Input::Elements),
        ] {
            let window = window_of("InputRegion { }", pointer);
            assert_eq!(window.placement().input, input);
        }
    }

    #[test]
    fn the_window_takes_regions_while_it_is_visible_only() {
        let regions = window_of("InputRegion { }", "regions");
        assert!(!takes_input_regions(regions.instance()));
        set_global(regions.instance(), "Surface", "visible", Value::Bool(true));
        assert!(takes_input_regions(regions.instance()));
        let none = window_of("InputRegion { }", "none");
        set_global(none.instance(), "Surface", "visible", Value::Bool(true));
        assert!(!takes_input_regions(none.instance()));
    }

    #[test]
    fn a_window_has_a_hook_for_what_its_definition_has() {
        let wanted = |body: &str| {
            let wanted = window_of(body, "all").wanted;
            (wanted.blur, wanted.input)
        };
        assert_eq!(wanted("Rectangle { }"), (false, false));
        assert_eq!(wanted("InputRegion { }"), (false, true));
        assert_eq!(wanted("BlurArea { }"), (true, false));
        assert_eq!(wanted("BlurArea { } InputRegion { }"), (true, true));
    }
}

mod handlers {
    use super::*;
    use std::assert_matches;

    fn handler(name: &str, parameters: &[(Option<&str>, &str)]) -> Handler {
        Handler {
            name: name.into(),
            parameters: parameters
                .iter()
                .map(|(name, ty)| Parameter {
                    name: name.map(String::from),
                    ty: (*ty).into(),
                })
                .collect(),
            returns: None,
            window: "Bar".into(),
        }
    }

    #[test]
    fn an_enum_a_handler_returns_answers_as_its_variant() {
        let answer = Value::EnumerationValue("EventResult".into(), "accept".into());
        assert_eq!(text(answer), "accept");
        assert_eq!(text(Value::Number(3.0)), "3");
    }

    #[test]
    fn arguments_take_the_types_of_the_handlers_parameters() {
        let set = handler(
            "set",
            &[
                (None, "string"),
                (None, "int"),
                (None, "float"),
                (None, "bool"),
            ],
        );
        let args = ["text", "-3", "0.5", "true"].map(String::from);
        assert_eq!(
            arguments(&set, &args),
            Ok(vec![
                Value::String("text".into()),
                Value::Number(-3.0),
                Value::Number(0.5),
                Value::Bool(true)
            ])
        );
        assert_eq!(
            arguments(&handler("step", &[(None, "int")]), &["1.5".into()]),
            Err(Refusal::new(
                ErrorCode::BadArguments,
                "argument 1 of `step` must be a whole number, not \"1.5\"",
            )
            .hint("usage: atria msg call step <int>"))
        );
        assert_eq!(
            arguments(
                &handler("show", &[(Some("visible"), "bool")]),
                &["yes".into()]
            ),
            Err(Refusal::new(
                ErrorCode::BadArguments,
                "argument `visible` of `show` must be true or false, not \"yes\"",
            )
            .hint("usage: atria msg call show <visible: bool>"))
        );
        assert!(arguments(&handler("pick", &[(None, "color")]), &["#fff".into()]).is_err());
    }

    #[test]
    fn handlers_are_listed_with_their_signatures() {
        let window = window(
            r#"import { LayerWindow } from "@atria/lib.slint";
            export component Shown inherits LayerWindow {
                namespace: "x";
                callback plain();
                callback set-level(level: float, muted: bool);
                callback anonymous(string, int) -> string;
                callback bad(color);
                in property <int> not-a-callback;
            }"#,
        );
        let listed: Vec<String> = window
            .handlers()
            .iter()
            .filter(|handler| handler.window == "Shown")
            .map(|handler| {
                let returns = handler
                    .returns
                    .as_deref()
                    .map_or(String::new(), |ty| format!(" -> {ty}"));
                format!("{}{returns}", handler.usage())
            })
            .collect();
        assert_eq!(
            listed,
            [
                "anonymous <string> <int> -> string",
                "bad <color>",
                "plain",
                "set-level <level: float> <muted: bool>"
            ]
        );
    }

    #[test]
    fn a_services_event_is_a_callback_the_window_takes_and_no_ipc_handler() {
        let window = window(
            r#"import { LayerWindow } from "@atria/lib.slint";
            export component Shown inherits LayerWindow {
                namespace: "x";
                callback audio-sink-changed(volume: float, muted: bool);
                callback plain(text: string);
                audio-sink-changed(volume, muted) => { }
            }"#,
        );
        let names: Vec<String> = window
            .handlers()
            .into_iter()
            .map(|handler| handler.name)
            .collect();
        assert_eq!(names, ["plain"]);
        assert!(window.declares("audio-sink-changed"));
        assert!(window.declares("plain"));
        assert!(
            window
                .call("audio-sink-changed", &["0.5".into(), "false".into()])
                .is_some(),
            "the service's event still reaches the window"
        );
    }

    #[test]
    fn a_call_parses_its_text_and_a_windows_request_reaches_the_runtime() {
        let (window, mut queue) = shown_with_queue(
            r#"import { LayerWindow, Shell } from "@atria/lib.slint";
            export component Shown inherits LayerWindow {
                namespace: "panel";
                starts-hidden: true;
                callback greet(name: string) -> string;
                greet(name) => { return "hello " + name; }
                callback count(n: int) -> int;
                count(n) => { return n + 1; }
                callback toggle-panel();
                toggle-panel => { Shell.toggle("panel"); }
            }"#,
            Vec::new(),
        );
        assert_eq!(
            window.call("greet", &["you".into()]),
            Some(Ok("hello you".into()))
        );
        assert_eq!(window.call("count", &["41".into()]), Some(Ok("42".into())));
        assert_eq!(window.call("nothing", &[]), None);
        let usage = "usage: atria msg call greet <name: string>";
        assert_eq!(
            window.call("greet", &[]),
            Some(Err(Refusal::new(
                ErrorCode::BadArguments,
                "`greet` takes 1 argument, not 0"
            )
            .hint(usage)))
        );
        assert_eq!(window.call("toggle-panel", &[]), Some(Ok(String::new())));
        assert_matches!(queue.try_recv(), Ok(Command::Toggle(namespace, None)) if namespace == "panel");
        let placement = window.placement();
        assert!(placement.starts_hidden);
        assert_eq!(placement.layer.namespace, "panel");
    }
}

#[test]
fn a_huge_duration_is_clamped_instead_of_panicking() {
    assert_eq!(duration(Some(&Value::Number(1e300))), Duration::MAX);
    assert_eq!(duration(Some(&Value::Number(f64::MAX))), Duration::MAX);
}
use atria_core::runtime::ServicesThread;

/// The layout origin a window-point action is moved by, read through the window's handles, follows
/// the screen as it moves.
#[test]
fn a_layout_origin_read_through_handles_follows_the_screen() {
    let (window, _queue) = named(
        r#"import { LayerWindow } from "@atria/lib.slint";
export component Shown inherits LayerWindow {
    namespace: "origin";
    anchors: { top: true, left: true };
    margins: { top: 10px, left: 20px, bottom: 0px, right: 0px };
}"#,
        "Shown",
    );
    let instance = window.instance();
    let globals = super::Globals::default();
    assert_eq!(super::layout_origin(instance, &globals), (20.0, 10.0));
    instance
        .set_global_property("Screen", "x", Value::Number(1920.0))
        .unwrap();
    instance
        .set_global_property("Screen", "y", Value::Number(40.0))
        .unwrap();
    assert_eq!(super::layout_origin(instance, &globals), (1940.0, 50.0));
}
