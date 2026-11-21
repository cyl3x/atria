//! The flow file an example owns (`media.toml`): the captures of its README media, each a list of
//! steps, parsed and checked whole before the shell starts.

use serde::Deserialize;

/// A flow file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Flow {
    /// Commands for sway, run once after the shell starts (gaps, borders).
    #[serde(default)]
    pub(crate) sway: Vec<String>,
    /// The icon theme of the run, written where the shell reads GTK's.
    #[serde(default, rename = "icon-theme")]
    pub(crate) icon_theme: Option<String>,
    /// Keys that override the example's `settings.toml` for the run.
    #[serde(default)]
    pub(crate) settings: toml::Table,
    /// Names of examples (`examples/NAME`) a terminal of the recording runs: each is staged at
    /// `~/atria/examples/NAME` with the `[settings]` of its own `media.toml` merged in.
    #[serde(default)]
    pub(crate) examples: Vec<String>,
    /// The terminals' look.
    #[serde(default)]
    pub(crate) terminal: Terminal,
    /// Steps that run after every capture, to bring the shell back to rest (`call panel-close`).
    #[serde(default)]
    pub(crate) between: Vec<String>,
    /// The captures, in order.
    pub(crate) capture: Vec<Capture>,
}

/// The colours of the demo terminals: `#rrggbb` text, 8 regular and 8 bright.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Terminal {
    pub(crate) background: Option<String>,
    pub(crate) foreground: Option<String>,
    #[serde(default)]
    pub(crate) regular: Vec<String>,
    #[serde(default)]
    pub(crate) bright: Vec<String>,
}

impl Terminal {
    /// A `foot.ini`: padding, the font the system resolves for monospace, and the colours.
    pub(crate) fn foot_ini(&self) -> String {
        let hex = |colour: &str| colour.trim_start_matches('#').to_owned();
        let mut lines = vec![
            "[main]".to_owned(),
            "pad=16x16".to_owned(),
            "font=monospace:size=10".to_owned(),
            String::new(),
            "[colors-dark]".to_owned(),
        ];
        if let Some(colour) = &self.background {
            lines.push(format!("background={}", hex(colour)));
        }
        if let Some(colour) = &self.foreground {
            lines.push(format!("foreground={}", hex(colour)));
        }
        for (name, list) in [("regular", &self.regular), ("bright", &self.bright)] {
            lines.extend(
                list.iter()
                    .enumerate()
                    .map(|(at, colour)| format!("{name}{at}={}", hex(colour))),
            );
        }
        lines.push(String::new());
        lines.join("\n")
    }
}

/// One picture or animation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capture {
    pub(crate) name: String,
    pub(crate) kind: Kind,
    /// The scales it is made at (1, 2 or both); a run at another scale skips it.
    #[serde(default)]
    pub(crate) scale: Scales,
    /// What the picture shows: `full`, a window's namespace, `NAMESPACE#ID` for an element or
    /// `NAMESPACE#*` for all the elements of a window.
    pub(crate) crop: String,
    /// Logical pixels added around the crop: one number, or `[top, right, bottom, left]`.
    #[serde(default)]
    pub(crate) margin: Margin,
    /// Which shell runs the steps: the runtime, the lock shell with its fixed password, or none
    /// (something in the session starts and stops it, and the steps reach whichever answers).
    #[serde(default)]
    pub(crate) shell: ShellKind,
    pub(crate) steps: Vec<String>,
    /// Frames a second of a gif: 15 or 30.
    #[serde(default = "default_fps")]
    pub(crate) fps: u32,
    /// The most bytes the gif may take.
    #[serde(default = "default_budget")]
    pub(crate) budget: u64,
    /// Also writes an H.264 MP4 of the same frames next to the gif; it has no budget.
    #[serde(default)]
    pub(crate) mp4: bool,
}

fn default_fps() -> u32 {
    15
}

fn default_budget() -> u64 {
    1_500_000
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Shot,
    Gif,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum Scales {
    One(u32),
    Many(Vec<u32>),
}

impl Default for Scales {
    fn default() -> Self {
        Self::One(1)
    }
}

impl Scales {
    pub(crate) fn has(&self, scale: u32) -> bool {
        match self {
            Self::One(one) => *one == scale,
            Self::Many(list) => list.contains(&scale),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum Margin {
    All(i32),
    Each([i32; 4]),
}

impl Default for Margin {
    fn default() -> Self {
        Self::All(0)
    }
}

impl Margin {
    /// `(top, right, bottom, left)`.
    pub(crate) fn sides(self) -> (i32, i32, i32, i32) {
        match self {
            Self::All(all) => (all, all, all, all),
            Self::Each([top, right, bottom, left]) => (top, right, bottom, left),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ShellKind {
    #[default]
    Atria,
    LockShell,
    None,
}

/// What a crop shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Crop {
    Full,
    Window(String),
    Element(String, Target),
    Elements(String),
}

impl Crop {
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        Ok(match text.split_once('#') {
            _ if text == "full" => Self::Full,
            None if !text.is_empty() => Self::Window(text.to_owned()),
            Some((window, "*")) if !window.is_empty() => Self::Elements(window.to_owned()),
            Some((window, id)) if !window.is_empty() && !id.is_empty() => {
                Self::Element(window.to_owned(), target(id))
            }
            _ => {
                return Err(format!(
                    "crop {text:?}: use full, NAMESPACE, NAMESPACE#ID or NAMESPACE#*"
                ));
            }
        })
    }
}

/// How a step names an element of a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Id(String),
    Label(String),
    Role(String),
}

/// One action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Call(String, Vec<String>),
    Show(String, String),
    Hide(String),
    Click(String, Target),
    /// A click with the secondary button, which opens a context menu.
    RightClick(String, Target),
    Hover(String, Target),
    Scroll(String, Target, i32),
    Type(String),
    /// Types a text a character at a time, this many milliseconds apart.
    SlowType(u64, String),
    Key(String),
    Chord(String),
    Wait(u64),
    Settle,
    /// Waits until a shell answers and has drawn its first frames.
    WaitUp,
    /// Waits until no shell answers.
    WaitGone,
    /// Keeps the pointer out of the frames until it moves.
    PointerOff,
    /// Prints a window's elements, to find what a step can name.
    Elements(String),
    Fakes(Vec<String>),
    /// A command for the session's sway, which may fail (`sway-quiet`: a window already gone).
    Sway(Vec<String>, bool),
    /// Sends a notification, with the buttons a banner shows (`key=Label`).
    Notify {
        app: String,
        summary: String,
        body: String,
        icon: String,
        actions: Vec<(String, String)>,
    },
    /// Puts a text on the clipboard.
    Copy(String),
    Record,
    Stop,
}

/// Words split on blanks; a double-quoted run is one word.
fn words(line: &str) -> Result<Vec<String>, String> {
    let mut list = Vec::new();
    let mut word = String::new();
    let (mut quoted, mut started) = (false, false);
    for character in line.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            blank if blank.is_whitespace() && !quoted => {
                if started {
                    list.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            other => {
                word.push(other);
                started = true;
            }
        }
    }
    if quoted {
        return Err("a quote is not closed".to_owned());
    }
    if started {
        list.push(word);
    }
    Ok(list)
}

fn target(word: &str) -> Target {
    match word.split_once('=') {
        Some(("label", label)) => Target::Label(label.to_owned()),
        Some(("role", role)) => Target::Role(role.to_owned()),
        _ => Target::Id(word.strip_prefix("id=").unwrap_or(word).to_owned()),
    }
}

/// A `notify` step from its words after the text: an icon name, which has no `=`, and `key=Label`
/// buttons.
fn notification(app: &str, summary: &str, body: &str, rest: &[String]) -> Result<Step, String> {
    let (icon, actions) = match rest.split_first() {
        Some((first, more)) if !first.contains('=') => (first.clone(), more),
        _ => (String::new(), rest),
    };
    let actions = actions
        .iter()
        .map(|action| {
            action
                .split_once('=')
                .filter(|(key, _label)| !key.is_empty())
                .map(|(key, label)| (key.to_owned(), label.to_owned()))
                .ok_or_else(|| "notify APP SUMMARY BODY [ICON] [KEY=LABEL...]".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Step::Notify {
        app: app.to_owned(),
        summary: summary.to_owned(),
        body: body.to_owned(),
        icon,
        actions,
    })
}

impl Step {
    pub(crate) fn parse(line: &str) -> Result<Self, String> {
        let line = line.trim();
        let (verb, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        if verb == "type" {
            // the text as written, blanks and quotes included
            return if rest.is_empty() {
                Err("type needs a text".to_owned())
            } else {
                Ok(Self::Type(rest.to_owned()))
            };
        }
        if verb == "slowtype" {
            let wrong = || format!("{line:?}: use slowtype MILLISECONDS TEXT");
            let (millis, text) = rest.split_once(char::is_whitespace).ok_or_else(wrong)?;
            let millis = millis.parse::<u64>().map_err(|_error| wrong())?;
            let text = text.trim_start();
            return if text.is_empty() {
                Err(wrong())
            } else {
                Ok(Self::SlowType(millis, text.to_owned()))
            };
        }
        if verb == "copy" {
            // the text as written, like `type`
            return if rest.is_empty() {
                Err("copy needs a text".to_owned())
            } else {
                Ok(Self::Copy(rest.to_owned()))
            };
        }
        let args = words(rest).map_err(|error| format!("{line:?}: {error}"))?;
        let wrong = |usage: &str| format!("{line:?}: use {usage}");
        let number = |word: &str| {
            word.parse::<i64>()
                .map_err(|_error| format!("{line:?}: {word:?} is no number"))
        };
        Ok(match (verb, args.as_slice()) {
            ("call", [name, rest @ ..]) => Self::Call(name.clone(), rest.to_vec()),
            ("show", [namespace]) => Self::Show(namespace.clone(), String::new()),
            ("show", [namespace, argument]) => Self::Show(namespace.clone(), argument.clone()),
            ("hide", [namespace]) => Self::Hide(namespace.clone()),
            ("click", [namespace, what]) => Self::Click(namespace.clone(), target(what)),
            ("rightclick", [namespace, what]) => Self::RightClick(namespace.clone(), target(what)),
            ("hover", [namespace, what]) => Self::Hover(namespace.clone(), target(what)),
            ("scroll", [namespace, what, notches]) => {
                let notches = i32::try_from(number(notches)?)
                    .map_err(|_error| format!("{line:?}: too many notches"))?;
                Self::Scroll(namespace.clone(), target(what), notches)
            }
            ("key", [key]) => Self::Key(key.clone()),
            ("chord", [chord]) => Self::Chord(chord.clone()),
            ("wait", [millis]) => Self::Wait(
                u64::try_from(number(millis)?)
                    .map_err(|_error| format!("{line:?}: no negative wait"))?,
            ),
            ("settle", []) => Self::Settle,
            ("wait-up", []) => Self::WaitUp,
            ("wait-gone", []) => Self::WaitGone,
            ("pointer-off", []) => Self::PointerOff,
            ("elements", [namespace]) => Self::Elements(namespace.clone()),
            ("fakes", [_, ..]) => Self::Fakes(args.clone()),
            ("sway", [_, ..]) => Self::Sway(args.clone(), false),
            ("sway-quiet", [_, ..]) => Self::Sway(args.clone(), true),
            ("notify", [app, summary, body, rest @ ..]) => {
                notification(app, summary, body, rest).map_err(|usage| wrong(&usage))?
            }
            ("record", []) => Self::Record,
            ("stop", []) => Self::Stop,
            ("call", _) => return Err(wrong("call HANDLER [ARGS...]")),
            ("show", _) => return Err(wrong("show NAMESPACE [ARGUMENT]")),
            ("hide", _) => return Err(wrong("hide NAMESPACE")),
            ("click" | "rightclick" | "hover", _) => {
                return Err(wrong("click NAMESPACE ID (or label=TEXT, role=ROLE)"));
            }
            ("scroll", _) => return Err(wrong("scroll NAMESPACE ID NOTCHES")),
            ("key", _) => return Err(wrong("key KEYSYM")),
            ("chord", _) => return Err(wrong("chord Ctrl+a")),
            ("wait", _) => return Err(wrong("wait MILLISECONDS")),
            ("fakes", _) => return Err(wrong("fakes ARGS...")),
            ("sway" | "sway-quiet", _) => return Err(wrong("sway COMMAND...")),
            ("elements", _) => return Err(wrong("elements NAMESPACE")),
            ("notify", _) => return Err(wrong("notify APP SUMMARY BODY [ICON] [KEY=LABEL...]")),
            ("settle" | "record" | "stop" | "wait-up" | "wait-gone" | "pointer-off", _) => {
                return Err(wrong(verb));
            }
            _ => return Err(format!("{line:?}: no step called {verb:?}")),
        })
    }
}

/// A capture with its steps and crop parsed.
#[derive(Debug)]
pub(crate) struct Plan {
    pub(crate) capture: Capture,
    pub(crate) crop: Crop,
    pub(crate) steps: Vec<Step>,
}

impl Flow {
    pub(crate) fn load(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|error| error.to_string())
    }

    pub(crate) fn between(&self) -> Result<Vec<Step>, String> {
        self.between.iter().map(|line| Step::parse(line)).collect()
    }
}

/// `base` (the text of an example's `settings.toml`) with the keys of `over` set over it.
pub(crate) fn merge_settings(base: &str, over: toml::Table) -> Result<String, String> {
    let mut table: toml::Table = toml::from_str(base).map_err(|error| error.to_string())?;
    table.extend(over);
    toml::to_string(&table).map_err(|error| error.to_string())
}

impl Plan {
    /// Parses the capture and checks its shape: a gif brackets frames with one `record` and one
    /// `stop`, a shot has neither.
    pub(crate) fn new(capture: Capture) -> Result<Self, String> {
        let name = capture.name.clone();
        let wrap = |error: String| format!("capture {name}: {error}");
        if capture.name.is_empty()
            || !capture
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(wrap("a name is letters, digits, - and _".to_owned()));
        }
        let scales = match &capture.scale {
            Scales::One(one) => vec![*one],
            Scales::Many(list) => list.clone(),
        };
        if scales.is_empty() || scales.iter().any(|scale| !(1..=2).contains(scale)) {
            return Err(wrap("scale is 1, 2 or a list of them".to_owned()));
        }
        if ![15, 30].contains(&capture.fps) {
            return Err(wrap("fps is 15 or 30".to_owned()));
        }
        if capture.kind == Kind::Shot
            && (capture.mp4 || capture.fps != 15 || capture.budget != default_budget())
        {
            return Err(wrap("fps, budget and mp4 are for a gif".to_owned()));
        }
        let crop = Crop::parse(&capture.crop).map_err(wrap)?;
        if capture.shell == ShellKind::None && crop != Crop::Full {
            return Err(wrap("with no shell the crop is full".to_owned()));
        }
        let steps = capture
            .steps
            .iter()
            .map(|line| Step::parse(line))
            .collect::<Result<Vec<_>, _>>()
            .map_err(wrap)?;
        let opens = steps.iter().filter(|step| **step == Step::Record).count();
        let closes = steps.iter().filter(|step| **step == Step::Stop).count();
        let record_at = steps.iter().position(|step| *step == Step::Record);
        let stop_at = steps.iter().position(|step| *step == Step::Stop);
        match capture.kind {
            Kind::Shot if opens + closes > 0 => {
                return Err(wrap("a shot has no record and stop".to_owned()));
            }
            Kind::Gif if opens != 1 || closes != 1 || record_at > stop_at => {
                return Err(wrap("a gif has one record, then one stop".to_owned()));
            }
            _ => {}
        }
        Ok(Self {
            capture,
            crop,
            steps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_is_a_verb_and_its_words() {
        assert_eq!(
            Step::parse("call menu-toggle launcher"),
            Ok(Step::Call("menu-toggle".into(), vec!["launcher".into()]))
        );
        assert_eq!(
            Step::parse(r#"click atria-bar "label=Home""#),
            Ok(Step::Click(
                "atria-bar".into(),
                Target::Label("Home".into())
            ))
        );
        // the text of `type` is taken as written
        assert_eq!(Step::parse("type a  b"), Ok(Step::Type("a  b".into())));
        assert_eq!(
            Step::parse("rightclick bar bar/tray"),
            Ok(Step::RightClick(
                "bar".into(),
                Target::Id("bar/tray".into())
            ))
        );
        assert!(Step::parse("rightclick bar").is_err());
        assert_eq!(
            Step::parse("slowtype 50 atria --config x"),
            Ok(Step::SlowType(50, "atria --config x".into()))
        );
        assert!(Step::parse("slowtype 50").is_err());
        assert!(Step::parse("slowtype fast a").is_err());
        assert_eq!(
            Step::parse("copy git rebase  main"),
            Ok(Step::Copy("git rebase  main".into()))
        );
        assert!(Step::parse("copy").is_err());
        assert_eq!(Step::parse("wait-up"), Ok(Step::WaitUp));
        assert!(Step::parse("wait-gone now").is_err());
        assert_eq!(Step::parse("pointer-off"), Ok(Step::PointerOff));
        assert!(Step::parse("wait soon").is_err());
        assert!(Step::parse("dance").is_err());
    }

    #[test]
    fn a_notification_has_an_icon_and_actions_after_its_text() {
        let notify = |line: &str| match Step::parse(line) {
            Ok(Step::Notify { icon, actions, .. }) => (icon, actions),
            other => panic!("{other:?}"),
        };
        assert_eq!(notify("notify A s b"), (String::new(), vec![]));
        assert_eq!(notify("notify A s b mail"), ("mail".into(), vec![]));
        let open = vec![("open".to_owned(), "Open it".to_owned())];
        assert_eq!(
            notify(r#"notify A s b firefox "open=Open it""#),
            ("firefox".into(), open.clone())
        );
        assert_eq!(
            notify(r#"notify A s b "open=Open it""#),
            (String::new(), open)
        );
        assert!(Step::parse("notify A s b mail open").is_err());
        assert!(Step::parse("notify A s b =Open").is_err());
        assert!(Step::parse("notify A s").is_err());
    }

    #[test]
    fn a_capture_without_a_shell_lists_the_examples_its_terminal_runs() {
        let flow = Flow::load(
            "examples = [\"cytria\"]\n[[capture]]\nname = \"x\"\nkind = \"shot\"\nshell = \"none\"\ncrop = \"full\"\nsteps = []",
        )
        .unwrap();
        assert_eq!(flow.examples, ["cytria"]);
        assert_eq!(flow.capture[0].shell, ShellKind::None);
        assert!(Plan::new(capture_of("shot", "none", "bar", "[]")).is_err());
        assert!(Plan::new(capture_of("shot", "none", "full", "[]")).is_ok());
    }

    fn capture_of(kind: &str, shell: &str, crop: &str, steps: &str) -> Capture {
        let text = format!(
            "name = \"x\"\nkind = \"{kind}\"\nshell = \"{shell}\"\ncrop = \"{crop}\"\nsteps = {steps}"
        );
        toml::from_str(&text).unwrap()
    }

    #[test]
    fn a_crop_names_a_window_an_element_or_all_of_them() {
        assert_eq!(Crop::parse("full"), Ok(Crop::Full));
        assert_eq!(Crop::parse("bar"), Ok(Crop::Window("bar".into())));
        assert_eq!(Crop::parse("bar#*"), Ok(Crop::Elements("bar".into())));
        assert_eq!(
            Crop::parse("bar#clock"),
            Ok(Crop::Element("bar".into(), Target::Id("clock".into())))
        );
        assert!(Crop::parse("#clock").is_err());
    }

    #[test]
    fn the_flows_settings_override_the_examples() {
        let flow = Flow::load(
            "[settings]\nwallpaper = \"~/w.png\"\n[[capture]]\nname = \"x\"\nkind = \"shot\"\ncrop = \"full\"\nsteps = []",
        )
        .unwrap();
        let merged: toml::Table = toml::from_str(
            &merge_settings(
                "wallpaper = \"\"\nstyle = \"dark\"\n[atria.lock.methods.password]",
                flow.settings,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(merged["wallpaper"].as_str(), Some("~/w.png"));
        assert_eq!(merged["style"].as_str(), Some("dark"));
        assert!(merged["atria"]["lock"].is_table());
    }

    fn capture(kind: &str, steps: &str) -> Capture {
        let text = format!("name = \"x\"\nkind = \"{kind}\"\ncrop = \"full\"\nsteps = {steps}");
        toml::from_str(&text).unwrap()
    }

    #[test]
    fn a_gif_brackets_its_frames_and_a_shot_has_none() {
        assert!(Plan::new(capture("gif", r#"["record", "wait 5", "stop"]"#)).is_ok());
        assert!(Plan::new(capture("gif", r#"["stop", "record"]"#)).is_err());
        assert!(Plan::new(capture("gif", r#"["settle"]"#)).is_err());
        assert!(Plan::new(capture("shot", r#"["record", "stop"]"#)).is_err());
        assert!(Plan::new(capture("shot", r#"["settle"]"#)).is_ok());
    }

    #[test]
    fn a_gif_sets_its_rate_budget_and_mp4() {
        let bare = capture("gif", r#"["record", "stop"]"#);
        assert_eq!((bare.fps, bare.budget, bare.mp4), (15, 1_500_000, false));
        let text =
            "name = \"x\"\nkind = \"gif\"\ncrop = \"full\"\nsteps = [\"record\", \"stop\"]\n";
        let set = |keys: &str| Plan::new(toml::from_str(&format!("{text}{keys}")).unwrap());
        let plan = set("fps = 30\nbudget = 6000000\nmp4 = true").unwrap();
        assert_eq!(
            (plan.capture.fps, plan.capture.budget, plan.capture.mp4),
            (30, 6_000_000, true)
        );
        assert!(set("fps = 24").is_err());
        let shot = "name = \"x\"\nkind = \"shot\"\ncrop = \"full\"\nsteps = []\n";
        assert!(Plan::new(toml::from_str(&format!("{shot}mp4 = true")).unwrap()).is_err());
    }
}
