//! The session of a media run: what `main` does before and around the captures. The outer half
//! prepares the fonts and the terminal's settings and enters private user, pid, mount and UTS
//! namespaces; the inner half, inside them, makes the curated desktop, starts a session per scale
//! with the example's scenario for the fakes, a wallpaper and terminals, and runs the captures in
//! it (the example again, as `--capture`). Nothing of the host shows but what is named here.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use atria_headless::{Gpu, Session, StartOptions};
use serde_json::Value;

use crate::apps::{self, Music};
use crate::flow::Flow;

/// What the user asked for.
pub(crate) struct Drive {
    pub(crate) example: PathBuf,
    pub(crate) out: PathBuf,
    /// The scales to run, in order.
    pub(crate) scales: Vec<u32>,
    /// A flow file instead of an example's directory: the tour.
    pub(crate) tour: Option<PathBuf>,
    /// `--gpu` or `--software`; the flow's `gpu` when neither.
    pub(crate) gpu: Option<bool>,
}

/// What the outer half hands the inner one.
pub(crate) struct Inner {
    pub(crate) example: PathBuf,
    pub(crate) out: PathBuf,
    pub(crate) scales: Vec<u32>,
    /// The flow the captures read, when it is not the example's own.
    pub(crate) flow: Option<PathBuf>,
    pub(crate) tour: bool,
    /// The recordings use the GPU: the session's sway on a render node, the shell on `gpu`.
    pub(crate) gpu: bool,
    /// A plain colour the session's wallpaper draws instead of the picture.
    pub(crate) background: Option<String>,
    /// The icon theme the programs' settings name.
    pub(crate) icon_theme: Option<String>,
    pub(crate) work: PathBuf,
    pub(crate) target: PathBuf,
    pub(crate) host_path: String,
    pub(crate) host_data_dirs: String,
}

/// The tools a media run needs on the `PATH`.
const TOOLS: [&str; 8] = [
    "ffmpeg",
    "foot",
    "grim",
    "notify-send",
    "sway",
    "swaybg",
    "unshare",
    "wl-copy",
];

fn runtime() -> Result<PathBuf, String> {
    std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "XDG_RUNTIME_DIR is not set".to_owned())
}

/// The repository this example was built in.
pub(crate) fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn wrap(path: &Path, error: impl std::fmt::Display) -> String {
    format!("{}: {error}", path.display())
}

fn which(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// Runs a program to its end; its failure is the run's.
fn run(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|error| format!("{program}: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} failed: {status}"))
    }
}

/// The fontconfig the run uses: the system's, with `conf_d` where it includes its rules and every
/// directory a font lives in, so that generic names resolve as on the desktop. `@CACHE@` is
/// filled in with `cache`.
pub(crate) fn fonts_conf(
    system: &str,
    conf_d: &Path,
    font_files: &[String],
    cache: &Path,
) -> String {
    let mut text = String::new();
    for line in system.lines() {
        let line = line.replace("/etc/fonts/conf.d", &conf_d.to_string_lossy());
        if !line.contains("</fontconfig>") {
            text.push_str(&line);
            text.push('\n');
        }
    }
    let dirs: BTreeSet<&str> = font_files
        .iter()
        .filter_map(|file| Path::new(file).parent()?.to_str())
        .collect();
    for dir in dirs {
        add(&mut text, &format!("  <dir>{dir}</dir>"));
    }
    add(
        &mut text,
        &format!("  <cachedir>{}</cachedir>", cache.display()),
    );
    text.push_str("</fontconfig>\n");
    text
}

/// A copy of the system's fontconfig whose `conf.d` also holds the user's rules at the place the
/// system includes them (generic names resolve in the order of the files).
fn font_config(dir: &Path, cache: &Path) -> Result<PathBuf, String> {
    let conf_d = dir.join("conf.d");
    fs::create_dir(&conf_d).map_err(|error| wrap(&conf_d, error))?;
    let link = |rule: &Path, name: &str| {
        // a rule that is not there (a dangling link) is left out
        if let Ok(real) = fs::canonicalize(rule) {
            symlink(real, conf_d.join(name)).map_err(|error| wrap(&conf_d.join(name), error))
        } else {
            Ok(())
        }
    };
    let list = |dir: &Path| -> Vec<PathBuf> {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        entries.sort();
        entries
    };
    for rule in list(Path::new("/etc/fonts/conf.d")) {
        let name = rule
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        if let Some(name) = name {
            link(&rule, &name)?;
        }
    }
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_default()
        .join("fontconfig");
    link(&config_home.join("fonts.conf"), "50-user-0-fonts.conf")?;
    for rule in list(&config_home.join("conf.d")) {
        if rule
            .extension()
            .is_some_and(|extension| extension == "conf")
            && let Some(name) = rule.file_name()
        {
            link(&rule, &format!("50-user-1-{}", name.to_string_lossy()))?;
        }
    }
    let listed = Command::new("fc-list")
        .args(["-f", "%{file}\\n"])
        .output()
        .map_err(|error| format!("fc-list: {error}"))?;
    let files: Vec<String> = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .map(str::to_owned)
        .collect();
    let system = fs::read_to_string("/etc/fonts/fonts.conf")
        .map_err(|error| wrap(Path::new("/etc/fonts/fonts.conf"), error))?;
    let file = dir.join("fonts.conf");
    fs::write(&file, fonts_conf(&system, &conf_d, &files, cache))
        .map_err(|error| wrap(&file, error))?;
    Ok(file)
}

/// The outer half: checks the tools, builds the binaries, prepares the fonts and enters the
/// namespaces, where the inner half runs. `Ok(false)` when a capture failed.
pub(crate) fn drive(drive: &Drive, flow: &Flow) -> Result<bool, String> {
    for tool in TOOLS {
        if which(tool).is_none() {
            return Err(format!("no {tool} on the PATH (nix develop has it)"));
        }
    }
    for program in &flow.programs {
        if which(program).is_none() {
            return Err(format!(
                "no {program} on the PATH: the flow names it as a program the stories open"
            ));
        }
    }
    check_icon_themes(flow, &std::env::var("XDG_DATA_DIRS").unwrap_or_default())?;
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    // target/<profile>/examples/media: the binaries the run starts are beside the profile's
    let target = exe
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or("the media binary is not in a target directory")?;
    if std::env::var_os("MEDIA_NO_BUILD").is_none() {
        let root = repo_root();
        run(Command::new("cargo")
            .current_dir(&root)
            .args(["build", "--locked", "-q"])
            .args([
                "-p",
                "atria",
                "-p",
                "atria-headless-fakes",
                "-p",
                "atria-headless-input",
            ])
            .args([
                "-p",
                "lock-shell",
                "-p",
                "atria-lock-pam",
                "--features",
                "test-confdir",
            ]))?;
    }
    fs::create_dir_all(&drive.out).map_err(|error| wrap(&drive.out, error))?;
    let runtime = runtime()?;
    // both go with the run, however it ends
    let work = tempfile::Builder::new()
        .prefix("media.")
        .tempdir_in(&runtime)
        .map_err(|error| wrap(&runtime, error))?;
    let fonts = tempfile::Builder::new()
        .prefix("media-fonts.")
        .tempdir_in(&runtime)
        .map_err(|error| wrap(&runtime, error))?;
    let fonts_file = font_config(fonts.path(), &work.path().join("fontcache"))?;
    own_entries(&flow.programs, &work.path().join("share/applications"))?;
    fs::write(work.path().join("foot.ini"), flow.terminal.foot_ini())
        .map_err(|error| wrap(&work.path().join("foot.ini"), error))?;
    let inner = Inner {
        example: drive.example.clone(),
        out: drive.out.clone(),
        scales: drive.scales.clone(),
        flow: drive.tour.clone().or_else(|| {
            std::env::var_os("MEDIA_FLOW")
                .filter(|flow| !flow.is_empty())
                .map(PathBuf::from)
        }),
        tour: drive.tour.is_some(),
        gpu: drive.gpu.unwrap_or(flow.gpu)
            && flow.capture.iter().any(|capture| capture.kind.records()),
        background: flow.background.clone(),
        icon_theme: std::env::var("MEDIA_ICON_THEME")
            .ok()
            .or_else(|| flow.icon_theme.clone()),
        work: work.path().to_path_buf(),
        target: target.clone(),
        host_path: std::env::var("PATH").unwrap_or_default(),
        host_data_dirs: std::env::var("XDG_DATA_DIRS").unwrap_or_default(),
    };
    // a private pid namespace, so the system dropdown lists only the session's processes; root
    // inside it (mapped to this user) is what lets it set the hostname and mask the host's /proc
    let mut command = Command::new("unshare");
    command
        .args([
            "--user",
            "--map-root-user",
            "--pid",
            "--mount",
            "--uts",
            "--fork",
            "--mount-proc",
        ])
        .arg(&exe)
        .args(inner.args())
        .env_clear()
        .envs(clean_env(&inner, &fonts_file, &runtime));
    let status = command
        .status()
        .map_err(|error| format!("unshare: {error}"))?;
    Ok(status.success())
}

/// A clean environment for everything the session starts: nothing of the host's but what is
/// named here.
fn clean_env(inner: &Inner, fonts_file: &Path, runtime: &Path) -> Vec<(String, OsString)> {
    let home = inner.work.join("home");
    let target = &inner.target;
    let bash = which("bash").unwrap_or_else(|| PathBuf::from("bash"));
    let mut env: Vec<(String, OsString)> = vec![
        (
            "PATH".into(),
            format!(
                "{}:{}:{}",
                inner.work.join("bin").display(),
                target.display(),
                inner.host_path
            )
            .into(),
        ),
        ("HOME".into(), home.clone().into()),
        ("XDG_RUNTIME_DIR".into(), runtime.into()),
        ("LANG".into(), "en_US.UTF-8".into()),
        ("LC_ALL".into(), "en_US.UTF-8".into()),
        ("XDG_DATA_DIRS".into(), inner.work.join("share").into()),
        ("TERM".into(), "xterm-256color".into()),
        ("SHELL".into(), bash.into()),
        ("USER".into(), "demo".into()),
        ("LOGNAME".into(), "demo".into()),
        ("FONTCONFIG_FILE".into(), fonts_file.into()),
        (
            "HEADLESS_FAKES_BIN".into(),
            target.join("headless-fakes").into(),
        ),
        ("MEDIA_WORK".into(), inner.work.clone().into()),
        ("GNUPGHOME".into(), home.join(".gnupg").into()),
        ("GSETTINGS_BACKEND".into(), "keyfile".into()),
        // NixOS's system bashrc would load the host's profile over this environment
        ("NOSYSBASHRC".into(), "1".into()),
        ("MEDIA_ATRIA".into(), target.join("atria").into()),
        ("MEDIA_LOCK_SHELL".into(), target.join("lock-shell").into()),
    ];
    // the icon theme, and where the lock shell's PAM stacks find the modules, from the dev shell
    for key in [
        "MEDIA_ICON_THEME",
        "ATRIA_TEST_PAM_MODULES",
        "PKG_CONFIG_PATH",
    ] {
        if let Some(value) = std::env::var_os(key) {
            env.push((key.to_owned(), value));
        }
    }
    env
}

impl Inner {
    /// The command line the inner half is started with.
    fn args(&self) -> Vec<OsString> {
        let scales = self
            .scales
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut args: Vec<OsString> = vec![
            "--inner".into(),
            self.example.clone().into(),
            self.out.clone().into(),
            "--scales".into(),
            scales.into(),
            "--work".into(),
            self.work.clone().into(),
            "--target".into(),
            self.target.clone().into(),
            "--host-path".into(),
            self.host_path.clone().into(),
            "--host-data-dirs".into(),
            self.host_data_dirs.clone().into(),
        ];
        if let Some(flow) = &self.flow {
            args.extend(["--flow".into(), flow.clone().into()]);
        }
        if self.tour {
            args.push("--tour".into());
        }
        if self.gpu {
            args.push("--gpu".into());
        }
        if let Some(colour) = &self.background {
            args.extend(["--background".into(), colour.into()]);
        }
        if let Some(theme) = &self.icon_theme {
            args.extend(["--icon-theme".into(), theme.into()]);
        }
        args
    }

    /// The inner half's arguments, as `args` makes them.
    pub(crate) fn parse(args: &[String]) -> Result<Self, String> {
        let usage = "usage: media --inner EXAMPLE OUT --scales 1,2 --work DIR --target DIR --host-path P --host-data-dirs D [--flow FILE] [--tour] [--gpu] [--background COLOUR] [--icon-theme NAME]";
        let mut words = args.iter();
        let mut positional = Vec::new();
        let (mut scales, mut work, mut target, mut host_path, mut host_data_dirs) =
            (None, None, None, None, None);
        let (mut flow, mut tour, mut gpu, mut background, mut icon_theme) =
            (None, false, false, None, None);
        while let Some(word) = words.next() {
            let mut value = || words.next().cloned().ok_or(usage);
            match word.as_str() {
                "--scales" => scales = Some(value()?),
                "--work" => work = Some(PathBuf::from(value()?)),
                "--target" => target = Some(PathBuf::from(value()?)),
                "--host-path" => host_path = Some(value()?),
                "--host-data-dirs" => host_data_dirs = Some(value()?),
                "--flow" => flow = Some(PathBuf::from(value()?)),
                "--tour" => tour = true,
                "--gpu" => gpu = true,
                "--background" => background = Some(value()?),
                "--icon-theme" => icon_theme = Some(value()?),
                _ => positional.push(PathBuf::from(word)),
            }
        }
        let [example, out] = <[PathBuf; 2]>::try_from(positional).map_err(|_error| usage)?;
        let scales = scales
            .ok_or(usage)?
            .split(',')
            .map(|scale| scale.parse::<u32>().map_err(|_error| usage.to_owned()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            example,
            out,
            scales,
            flow,
            tour,
            gpu,
            background,
            icon_theme,
            work: work.ok_or(usage)?,
            target: target.ok_or(usage)?,
            host_path: host_path.ok_or(usage)?,
            host_data_dirs: host_data_dirs.unwrap_or_default(),
        })
    }
}

/// Memory, uptime and load are not namespaced: a modest laptop that has run a few hours.
const MEMINFO: &str = "\
MemTotal:       16384000 kB
MemFree:         6291456 kB
MemAvailable:   10485760 kB
Buffers:          262144 kB
Cached:          3670016 kB
SwapCached:            0 kB
Active:          4194304 kB
Inactive:        2097152 kB
SwapTotal:       4194304 kB
SwapFree:        4194304 kB
Dirty:                 0 kB
Shmem:            524288 kB
SReclaimable:     524288 kB
";

/// Appends a line.
fn add(out: &mut String, line: &str) {
    out.push_str(line);
    out.push('\n');
}

/// The expression of a soft glow centred at (`x`, `y`) of the picture, of deviation `d` of its width.
fn glow(x: f64, y: f64, d: f64) -> String {
    format!("exp(-((X-W*{x})*(X-W*{x})+(Y-H*{y})*(Y-H*{y}))/(2*(W*{d})*(W*{d})))")
}

fn write(path: &Path, text: impl AsRef<[u8]>) -> Result<(), String> {
    fs::write(path, text).map_err(|error| wrap(path, error))
}

fn mkdirs(paths: &[&Path]) -> Result<(), String> {
    for path in paths {
        fs::create_dir_all(path).map_err(|error| wrap(path, error))?;
    }
    Ok(())
}

/// The icon-theme directories a run links: the host's data directories, then the system's.
pub(crate) fn icon_roots(host_data_dirs: &str) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = host_data_dirs
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .collect();
    roots.push(PathBuf::from("/run/current-system/sw/share"));
    if let Ok(users) = fs::read_dir("/etc/profiles/per-user") {
        let mut users: Vec<PathBuf> = users
            .flatten()
            .map(|user| user.path().join("share"))
            .collect();
        users.sort();
        roots.extend(users);
    }
    roots.push(PathBuf::from("/usr/share"));
    roots
}

/// The themes among `wanted` that no root has under `icons/NAME/index.theme`.
fn missing_icon_themes<'a>(wanted: &[&'a str], roots: &[PathBuf]) -> Vec<&'a str> {
    wanted
        .iter()
        .copied()
        .filter(|theme| {
            !roots
                .iter()
                .any(|root| root.join("icons").join(theme).join("index.theme").is_file())
        })
        .collect()
}

/// Stops a run whose flow names an icon theme the session would not find, before any capture:
/// the pictures would show empty docks and trays.
fn check_icon_themes(flow: &Flow, host_data_dirs: &str) -> Result<(), String> {
    let env = std::env::var("MEDIA_ICON_THEME").ok();
    let setting = |key: &str| flow.settings.get(key).and_then(toml::Value::as_str);
    let wanted: Vec<&str> = [
        env.as_deref().or(flow.icon_theme.as_deref()),
        setting("icon-theme"),
        setting("app-icon-theme"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let missing = missing_icon_themes(&wanted, &icon_roots(host_data_dirs));
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "no icon theme {} under icons/ in XDG_DATA_DIRS or the system's data directories: \
             install it or add its share directory to XDG_DATA_DIRS",
            missing.join(", ")
        ))
    }
}

/// The desktop entries the programs ship, so that the launcher lists them as they are.
fn own_entries(programs: &[String], applications: &Path) -> Result<(), String> {
    mkdirs(&[applications])?;
    for program in programs {
        let Some(binary) = which(program).and_then(|path| fs::canonicalize(path).ok()) else {
            continue;
        };
        let Some(shared) = binary.parent().and_then(Path::parent) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(shared.join("share/applications")) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().extension().is_some_and(|ext| ext == "desktop") {
                fs::copy(entry.path(), applications.join(entry.file_name()))
                    .map_err(|error| wrap(&entry.path(), error))?;
            }
        }
    }
    Ok(())
}

/// The curated desktop of the run: the applications of `tools/media/applications` and the
/// system's icon themes.
fn desktop(inner: &Inner, home: &Path, data: &Path) -> Result<(), String> {
    let work = &inner.work;
    let applications = repo_root().join("tools/media/applications");
    for entry in fs::read_dir(&applications)
        .map_err(|error| wrap(&applications, error))?
        .flatten()
    {
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|extension| extension == "desktop")
        {
            fs::copy(&path, data.join("applications").join(entry.file_name()))
                .map_err(|error| wrap(&path, error))?;
        }
    }
    // a launcher passes no file, and a viewer opens on a picture
    let eog = data.join("applications/org.gnome.eog.desktop");
    if let Ok(text) = fs::read_to_string(&eog) {
        let picture = home.join("Pictures/wallpaper.png");
        write(
            &eog,
            text.replace("Exec=eog %U", &format!("Exec=eog {}", picture.display())),
        )?;
    }
    let foot = data.join("applications/foot.desktop");
    let text = fs::read_to_string(&foot).map_err(|error| wrap(&foot, error))?;
    write(
        &foot,
        text.replace("@RCFILE@", &work.join("bashrc").to_string_lossy())
            .replace("@FOOTINI@", &work.join("foot.ini").to_string_lossy()),
    )?;
    for root in icon_roots(&inner.host_data_dirs) {
        let Ok(themes) = fs::read_dir(root.join("icons")) else {
            continue;
        };
        let mut themes: Vec<PathBuf> = themes.flatten().map(|theme| theme.path()).collect();
        themes.sort();
        for theme in themes {
            let link = theme.file_name().map(|name| data.join("icons").join(name));
            if let Some(link) = link
                && theme.join("index.theme").is_file()
                && fs::symlink_metadata(&link).is_err()
            {
                symlink(&theme, &link).map_err(|error| wrap(&link, error))?;
            }
        }
    }
    // demo content for the terminals
    write(
        &home.join("demo/notes.txt"),
        "Shopping list\n  - oat milk\n  - coffee beans\n  - lemons\n\nCall the dentist on Tuesday.\n",
    )?;
    mkdirs(&[
        &home.join("demo/photos"),
        &home.join("demo/music"),
        &home.join("demo/projects"),
    ])?;
    write(&home.join("demo/photos/README.md"), "# Trip\n")?;
    mkdirs(&[&home.join("Downloads")])?;
    write(&home.join("Downloads/ubuntu-24.04.iso"), "")?;
    for (file, title) in [
        ("invoice.pdf", "Invoice"),
        ("talk-slides.pdf", "Talk slides"),
    ] {
        write(&home.join("Downloads").join(file), apps::pdf(title))?;
    }
    write(&home.join("demo/projects/todo.txt"), "TODO\n")?;
    Ok(())
}

/// A wallpaper and a cover made here: smooth four-colour gradients with soft glows.
fn pictures(work: &Path, home: &Path) -> Result<(), String> {
    let (g1, g2, g3) = (
        glow(0.75, 0.30, 0.20),
        glow(0.25, 0.75, 0.25),
        glow(0.55, 0.55, 0.12),
    );
    let wallpaper = work.join("wallpaper.png");
    run(Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("gradients=s=2560x1600:c0=0x1b2a49:c1=0x3a2d63:c2=0x234e6b:c3=0x0f1a2e:nb_colors=4:type=linear:speed=0:seed=11:x0=0:y0=0:x1=2560:y1=1600:d=1")
        .args(["-frames:v", "1", "-vf"])
        .arg(format!(
            "format=gbrp,geq=r='clip(r(X,Y)+70*{g1}+20*{g2}+30*{g3},0,255)':g='clip(g(X,Y)+30*{g1}+60*{g2}+20*{g3},0,255)':b='clip(b(X,Y)+90*{g1}+70*{g2}+50*{g3},0,255)',format=rgb24"
        ))
        .arg(&wallpaper))?;
    // the same picture where a flow's `wallpaper = "~/Pictures/wallpaper.png"` finds it
    mkdirs(&[&home.join("Pictures")])?;
    fs::copy(&wallpaper, home.join("Pictures/wallpaper.png"))
        .map_err(|error| wrap(&wallpaper, error))?;
    let (c1, c2) = (glow(0.30, 0.30, 0.22), glow(0.75, 0.70, 0.28));
    run(Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("gradients=s=512x512:c0=0xff6a88:c1=0xffb199:c2=0x6a5acd:c3=0x1f3b73:nb_colors=4:type=radial:speed=0:seed=5:d=1")
        .args(["-frames:v", "1", "-vf"])
        .arg(format!(
            "format=gbrp,geq=r='clip(r(X,Y)+40*{c1},0,255)':g='clip(g(X,Y)+30*{c1}+20*{c2},0,255)':b='clip(b(X,Y)+50*{c2},0,255)',format=rgb24"
        ))
        .arg(work.join("cover.png")))?;
    let scenario = repo_root().join("tools/media/scenario.toml");
    fs::copy(&scenario, work.join("scenario.toml")).map_err(|error| wrap(&scenario, error))?;
    Ok(())
}

fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|error| wrap(path, error))
}

/// A program of `bin/` that stands in for one the session must not run for real.
fn tool_shim(inner: &Inner, name: &str, body: &str) -> Result<(), String> {
    let bash = which("bash").unwrap_or_else(|| PathBuf::from("bash"));
    let path = inner.work.join("bin").join(name);
    write(&path, format!("#!{}\n{body}\n", bash.display()))?;
    make_executable(&path)
}

/// The two commands whose real versions the session must not run: `cargo` prints a build, and
/// `pkexec` (setuid, it would reach the host's polkitd) asks the fake authority instead.
fn shims(inner: &Inner) -> Result<(), String> {
    mkdirs(&[&inner.work.join("bin")])?;
    tool_shim(
        inner,
        "cargo",
        "printf '   Compiling libc v0.2.155\\n'; sleep 0.15\nfor crate in cfg-if memchr serde tokio slint; do printf '   Compiling %s\\n' \"$crate\"; sleep 0.15; done\nprintf '    Finished `release` profile [optimized] target(s) in 4.31s\\n'",
    )?;
    // pkexec is setuid and would reach the host's polkitd: the fake authority gets the question
    // with the message systemd's units carry, and the outcome reads as pkexec prints it
    tool_shim(
        inner,
        "pkexec",
        "if [ \"$1 $2\" = 'systemctl restart' ]; then\n  message=\"Authentication is required to restart '${3%.service}.service'.\"\nelse\n  message=\"Authentication is required to run \\`$*' as the super user\"\nfi\nif [ \"$(headless-fakes polkit request --message \"$message\")\" = authorized ]; then exit 0; fi\necho 'Error executing command as another user: Request dismissed'\nexit 126",
    )
}

/// A git repository with a commit to make, a throwaway key and a gpg-agent that asks for its
/// passphrase through `pinentry-atria`. The agent starts in `session`, so that the pinentry
/// finds the shell.
fn signing(inner: &Inner, session: &Session, home: &Path) -> Result<(), String> {
    let gnupg = home.join(".gnupg");
    mkdirs(&[&gnupg, &home.join("Downloads")])?;
    fs::set_permissions(&gnupg, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .map_err(|error| wrap(&gnupg, error))?;
    write(
        &gnupg.join("gpg-agent.conf"),
        format!(
            "pinentry-program {}\ndefault-cache-ttl 0\nmax-cache-ttl 0\n",
            inner.target.join("pinentry-atria").display()
        ),
    )?;
    let gpg = which("gpg").ok_or("no gpg on the PATH")?;
    write(
        &home.join(".gitconfig"),
        format!(
            "[user]\n\tname = Ada Demo\n\temail = ada@example.org\n\tsigningkey = ada@example.org\n[gpg]\n\tprogram = {}\n[init]\n\tdefaultBranch = main\n",
            gpg.display()
        ),
    )?;
    let ran = |program: &str, args: &[&str]| -> Result<(), String> {
        let mut command = session
            .command(program)
            .map_err(|error| error.to_string())?;
        run(command
            .args(args)
            .current_dir(home.join("demo"))
            .stdout(Stdio::null())
            .stderr(Stdio::null()))
    };
    // an agent of an earlier session has that session's environment
    drop(ran("gpgconf", &["--kill", "gpg-agent"]));
    if ran("gpg", &["--list-secret-keys", "ada@example.org"]).is_err() {
        ran(
            "gpg",
            &[
                "--batch",
                "--pinentry-mode",
                "loopback",
                "--passphrase",
                "correct horse",
                "--quick-generate-key",
                "Ada Demo <ada@example.org>",
                "ed25519",
                "sign",
                "never",
            ],
        )?;
        drop(ran("gpgconf", &["--kill", "gpg-agent"]));
    }
    if !home.join("demo/.git").is_dir() {
        ran("git", &["init", "-q"])?;
        ran("git", &["add", "notes.txt"])?;
    }
    Ok(())
}

/// The shells' rc files: a short prompt, no `^[` at it where a flow's Escape reaches a terminal;
/// the tour's terminal has a TERM with a terminfo entry, a quiet log, the settings the runner
/// reads and the renderer of the recordings, as the shells the runner starts have them.
fn rc_files(inner: &Inner, home: &Path, session: &Path) -> Result<(), String> {
    let work = &inner.work;
    write(
        &work.join("bashrc"),
        format!(
            "PS1='$ '\nstty -echoctl\nexport GPG_TTY=$(tty)\ncd '{}'\n",
            home.join("demo").display()
        ),
    )?;
    mkdirs(&[&home.join("atria")])?;
    let renderer = if inner.gpu { " ATRIA_RENDERER=gpu" } else { "" };
    write(
        &work.join("tour-bashrc"),
        format!(
            "PS1='~/atria $ '\nstty -echoctl\nexport TERM=xterm-256color RUST_LOG=off ATRIA_TEST_MODE=1{renderer}\nexport XDG_CONFIG_HOME='{}'\ncd '{}'\n",
            session.join("media-config").display(),
            home.join("atria").display()
        ),
    )?;
    // a small program in ANSI colours for the first terminal to show
    let code = [
        "\x1b[90m// greets everyone\x1b[0m",
        "\x1b[35muse\x1b[0m std::fmt;",
        "",
        "\x1b[35mfn\x1b[0m \x1b[34mmain\x1b[0m() {",
        "    \x1b[35mlet\x1b[0m names = [\x1b[32m\"Ada\"\x1b[0m, \x1b[32m\"Grace\"\x1b[0m, \x1b[32m\"Linus\"\x1b[0m];",
        "    \x1b[35mfor\x1b[0m name \x1b[35min\x1b[0m names {",
        "        \x1b[36mprintln!\x1b[0m(\x1b[32m\"hello, {name}\"\x1b[0m);",
        "    }",
        "    \x1b[36mprintln!\x1b[0m(\x1b[32m\"{} greeted\"\x1b[0m, names.\x1b[34mlen\x1b[0m());",
        "}",
    ];
    write(&work.join("code.ansi"), code.join("\n") + "\n")
}

/// The host's size, uptime and load are not namespaced: bind modest ones over them.
fn mask_proc(work: &Path) -> Result<(), String> {
    let dir = work.join("proc");
    mkdirs(&[&dir])?;
    write(&dir.join("meminfo"), MEMINFO)?;
    write(&dir.join("uptime"), "10837.52 82000.11\n")?;
    write(&dir.join("loadavg"), "0.45 0.52 0.48 1/312 24681\n")?;
    for file in ["meminfo", "uptime", "loadavg"] {
        run(Command::new("mount")
            .arg("--bind")
            .arg(dir.join(file))
            .arg(Path::new("/proc").join(file)))?;
    }
    Ok(())
}

/// How many windows with an app id a `swaymsg -t get_tree` shows.
pub(crate) fn app_windows(tree: &Value) -> usize {
    match tree {
        Value::Object(object) => {
            usize::from(object.get("app_id").is_some_and(|id| !id.is_null()))
                + object.values().map(app_windows).sum::<usize>()
        }
        Value::Array(items) => items.iter().map(app_windows).sum(),
        _ => 0,
    }
}

/// One session of a run, and what it starts.
struct Desktop<'a> {
    session: &'a Session,
    inner: &'a Inner,
    home: PathBuf,
}

impl Desktop<'_> {
    fn windows(&self) -> usize {
        self.session
            .command("swaymsg")
            .ok()
            .and_then(|mut command| command.args(["-t", "get_tree"]).output().ok())
            .and_then(|output| serde_json::from_slice::<Value>(&output.stdout).ok())
            .map_or(0, |tree| app_windows(&tree))
    }

    fn wait_for_windows(&self, count: usize) -> Result<(), String> {
        let until = Instant::now() + Duration::from_secs(60);
        while self.windows() < count {
            if Instant::now() > until {
                return Err(format!("{count} windows did not show within 60 s"));
            }
            crate::pause(Duration::from_millis(200));
        }
        Ok(())
    }

    fn spawn(&self, words: &[&str]) -> Result<(), String> {
        let words: Vec<OsString> = words.iter().map(OsString::from).collect();
        self.session
            .spawn(&words)
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn swaymsg(&self, args: &[&str]) -> Result<(), String> {
        let mut command = self
            .session
            .command("swaymsg")
            .map_err(|error| error.to_string())?;
        run(command.args(args).stdout(Stdio::null()))
    }

    /// One terminal: its app id, title and commands. The shell inside has a clean environment and
    /// a short prompt.
    fn terminal(&self, app_id: &str, title: &str, commands: &str) -> Result<(), String> {
        let work = &self.inner.work;
        let script = format!(
            "cd '{}'; {commands}; exec bash --rcfile '{}'",
            self.home.join("demo").display(),
            work.join("bashrc").display()
        );
        self.spawn(&[
            "foot",
            "-c",
            &work.join("foot.ini").to_string_lossy(),
            "--app-id",
            app_id,
            "--title",
            title,
            "-e",
            "env",
            "-i",
            &format!("HOME={}", self.home.display()),
            "TERM=xterm-256color",
            &format!("PATH={}", self.inner.host_path),
            "bash",
            "--norc",
            "-c",
            &script,
        ])
    }

    /// Starts the window `name` of `apps` and waits until it shows.
    fn window(&self, name: &str, count: usize) -> Result<(), String> {
        let words = apps::window_words(name, &self.inner.work, &self.home)
            .ok_or_else(|| format!("no window called {name}"))?;
        let words: Vec<&str> = words.iter().map(String::as_str).collect();
        self.spawn(&words)?;
        self.wait_for_windows(count)
    }

    /// Three tiled windows, as the shell is meant to be used: a terminal on the left, the editor
    /// and the file manager stacked on the right. The tour has the terminal that runs the shells,
    /// the editor and the music player side by side.
    fn windows_up(&self) -> Result<(), String> {
        let work = &self.inner.work;
        if self.inner.tour {
            // a bash with readline, which Ctrl+L needs (stdenv's has none)
            let bash = std::env::split_paths(&self.inner.host_path)
                .map(|dir| dir.join("bash"))
                .filter(|candidate| candidate.is_file())
                .find(|candidate| {
                    Command::new(candidate)
                        .args(["-ic", "bind -P"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|status| status.success())
                })
                .unwrap_or_else(|| PathBuf::from("bash"));
            self.spawn(&[
                "foot",
                "-c",
                &work.join("foot.ini").to_string_lossy(),
                "--app-id",
                "foot",
                "--title",
                "~/atria",
                "-e",
                &bash.to_string_lossy(),
                "--rcfile",
                &work.join("tour-bashrc").to_string_lossy(),
            ])?;
            self.wait_for_windows(1)?;
            self.window("editor", 2)?;
            self.window("music", 3)?;
            self.swaymsg(&["[app_id=foot]", "focus"])
        } else {
            self.terminal(
                "foot",
                "~/demo",
                &format!(
                    "ls --color=always -F; echo; cat notes.txt; echo; echo; cat '{}'",
                    work.join("code.ansi").display()
                ),
            )?;
            self.wait_for_windows(1)?;
            self.window("editor", 2)?;
            self.swaymsg(&["splitv"])?;
            self.window("files", 3)
        }
    }
}

/// The page that lists the captures of `captures-*.json` files in `out`.
pub(crate) fn index_html(example: &str, captures: &[Value]) -> String {
    let text = |value: &Value, key: &str| match value.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => "null".to_owned(),
        Some(other) => other.to_string(),
    };
    let mut page = String::from("<!doctype html><meta charset=\"utf-8\"><title>media</title>\n");
    page.push_str("<style>body{font:14px sans-serif;margin:2em;background:#222;color:#ddd}figure{margin:1em 0}img{max-width:100%;border:1px solid #444}</style>\n");
    add(&mut page, &format!("<h1>{example} media</h1>"));
    let ok = |capture: &&Value| capture.get("ok") == Some(&Value::Bool(true));
    for capture in captures.iter().filter(ok) {
        let frames = if text(capture, "kind") == "gif" {
            format!(", {} frames", text(capture, "frames"))
        } else {
            String::new()
        };
        add(
            &mut page,
            &format!(
                "<figure><img src=\"{}\"><figcaption>{}: {}, scale {}, {}x{} px{frames}, {} bytes</figcaption></figure>",
                text(capture, "file"),
                text(capture, "name"),
                text(capture, "kind"),
                text(capture, "scale"),
                text(capture, "width"),
                text(capture, "height"),
                text(capture, "bytes"),
            ),
        );
    }
    for capture in captures.iter().filter(|capture| !ok(capture)) {
        add(
            &mut page,
            &format!(
                "<p>FAILED {} at scale {}: {}</p>",
                text(capture, "name"),
                text(capture, "scale"),
                text(capture, "error")
            ),
        );
    }
    page
}

fn write_index(out: &Path, example: &Path) -> Result<(), String> {
    let mut files: Vec<PathBuf> = fs::read_dir(out)
        .map_err(|error| wrap(out, error))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.starts_with("captures-")
                        && Path::new(name)
                            .extension()
                            .is_some_and(|extension| extension == "json")
                })
        })
        .collect();
    files.sort();
    let mut captures = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).map_err(|error| wrap(&file, error))?;
        let list: Vec<Value> = serde_json::from_str(&text).map_err(|error| wrap(&file, error))?;
        captures.extend(list);
    }
    let name = example
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    write(&out.join("index.html"), index_html(&name, &captures))
}

/// The inner half, in the namespaces with a clean environment: the desktop, then a session per
/// scale in which the captures run. `Ok(false)` when one failed.
pub(crate) fn inner(inner: &Inner) -> Result<bool, String> {
    run(Command::new("hostname").arg("demo"))?;
    let work = &inner.work;
    let home = work.join("home");
    let data = work.join("share");
    let runtime = runtime()?;
    let suffix = work.extension().map_or_else(
        || "run".to_owned(),
        |suffix| suffix.to_string_lossy().into_owned(),
    );
    let name = format!("media-{suffix}");
    let root = runtime.join("atria-headless");
    mkdirs(&[
        &home.join("demo"),
        &data.join("applications"),
        &data.join("icons"),
    ])?;
    mask_proc(work)?;
    desktop(inner, &home, &data)?;
    // the system's fonts, as the shell and the terminals will find them
    let mut fonts = Vec::new();
    for family in ["sans-serif", "monospace"] {
        let matched = Command::new("fc-match")
            .arg(family)
            .output()
            .map_err(|error| format!("fc-match: {error}"))?;
        fonts.extend(matched.stdout);
    }
    write(&inner.out.join("fonts.txt"), fonts)?;
    pictures(work, &home)?;
    apps::make_tracks(work, &work.join("cover.png"))?;
    shims(inner)?;
    let session = Session::new(&root, &name)
        .map_err(|error| error.to_string())?
        .with_tool_dirs([work.join("bin"), inner.target.clone()]);
    rc_files(inner, &home, session.dir())?;
    let result = scales(inner, &session, &home);
    session.stop().map_err(|error| error.to_string())?;
    drop(fs::remove_dir_all(session.dir()));
    let failed = !result?;
    write_index(&inner.out, &inner.example)?;
    Ok(!failed)
}

fn scales(inner: &Inner, session: &Session, home: &Path) -> Result<bool, String> {
    let work = &inner.work;
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let mut ok = true;
    for &scale in &inner.scales {
        // a fresh session per scale: the output's mode and the windows start from the same state
        session
            .start(&StartOptions {
                scale: f64::from(scale),
                gpu: inner.gpu.then_some(Gpu::First),
                ..StartOptions::default()
            })
            .map_err(|error| error.to_string())?;
        let desktop = Desktop {
            session,
            inner,
            home: home.to_path_buf(),
        };
        if scale == 2 {
            desktop.swaymsg(&["output", "*", "resolution", "2560x1600", "scale", "2"])?;
        }
        session
            .fakes(Some(&work.join("scenario.toml")), None)
            .map_err(|error| error.to_string())?;
        // swaybg draws the picture (or the flow's plain colour) as a background layer, as `output * bg`
        // would (the session's sway.conf turns sway's own swaybg off)
        let picture = work.join("wallpaper.png").to_string_lossy().into_owned();
        desktop.spawn(&match &inner.background {
            Some(colour) => vec!["swaybg", "-o", "*", "-c", colour],
            None => vec!["swaybg", "-o", "*", "-i", &picture, "-m", "fill"],
        })?;
        signing(inner, session, home)?;
        apps::configure(
            &[home.join(".config"), session.dir().join("media-config")],
            work,
            inner.icon_theme.as_deref(),
        )?;
        let music = Music::start(session, work)?;
        desktop.windows_up()?;
        let mut capture = session.command(&exe).map_err(|error| error.to_string())?;
        capture
            .arg("--capture")
            .arg(&inner.example)
            .arg(&inner.out)
            .args(["--scale", &scale.to_string()]);
        if inner.gpu {
            capture.env("MEDIA_GPU", "1");
        }
        if let Some(flow) = &inner.flow {
            capture.arg("--flow").arg(flow);
        }
        let status = capture
            .status()
            .map_err(|error| format!("{}: {error}", exe.display()))?;
        ok &= status.success();
        drop(music);
        session.stop().map_err(|error| error.to_string())?;
    }
    Ok(ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_fontconfig_includes_the_copied_rules_and_every_font_directory() {
        let system = "<?xml version=\"1.0\"?>\n<fontconfig>\n  <include ignore_missing=\"yes\">/etc/fonts/conf.d</include>\n  <dir>/usr/share/fonts</dir>\n</fontconfig>\n";
        let files = [
            "/a/fonts/x.ttf".to_owned(),
            "/b/fonts/y.ttf".to_owned(),
            "/a/fonts/z.ttf".to_owned(),
        ];
        let text = fonts_conf(
            system,
            Path::new("/run/f/conf.d"),
            &files,
            Path::new("/run/c"),
        );
        assert!(text.contains("<include ignore_missing=\"yes\">/run/f/conf.d</include>"));
        assert!(text.contains("<dir>/usr/share/fonts</dir>"));
        // each directory once, in order
        assert!(text.contains("  <dir>/a/fonts</dir>\n  <dir>/b/fonts</dir>\n  <cachedir>/run/c</cachedir>\n</fontconfig>\n"));
        assert_eq!(text.matches("</fontconfig>").count(), 1);
        assert_eq!(text.matches("<dir>/a/fonts</dir>").count(), 1);
    }

    #[test]
    fn a_glow_is_an_expression_of_the_picture_size() {
        assert_eq!(
            glow(0.5, 0.25, 0.1),
            "exp(-((X-W*0.5)*(X-W*0.5)+(Y-H*0.25)*(Y-H*0.25))/(2*(W*0.1)*(W*0.1)))"
        );
    }

    #[test]
    fn the_windows_of_a_tree_are_its_objects_with_an_app_id() {
        let tree = json!({
            "type": "root", "app_id": null,
            "nodes": [
                { "app_id": "foot", "nodes": [] },
                { "app_id": null, "nodes": [{ "app_id": "a" }, { "name": "no id" }] },
            ],
            "floating_nodes": [{ "app_id": "b" }],
        });
        assert_eq!(app_windows(&tree), 3);
        assert_eq!(app_windows(&json!(null)), 0);
        assert_eq!(app_windows(&json!([])), 0);
    }

    #[test]
    fn the_index_lists_the_captures_and_then_the_failures() {
        let captures = [
            json!({ "ok": true, "name": "shot", "kind": "shot", "scale": 1, "width": 10, "height": 20, "bytes": 99, "file": "shot.png" }),
            json!({ "ok": false, "name": "bad", "scale": 2, "error": "clipped" }),
            json!({ "ok": true, "name": "show", "kind": "gif", "scale": 2, "width": 4, "height": 5, "bytes": 7, "frames": 30, "file": "show.gif" }),
        ];
        let page = index_html("noctria", &captures);
        let lines: Vec<&str> = page.lines().collect();
        assert_eq!(lines.get(2), Some(&"<h1>noctria media</h1>"));
        assert_eq!(
            lines.get(3),
            Some(
                &"<figure><img src=\"shot.png\"><figcaption>shot: shot, scale 1, 10x20 px, 99 bytes</figcaption></figure>"
            )
        );
        assert_eq!(
            lines.get(4),
            Some(
                &"<figure><img src=\"show.gif\"><figcaption>show: gif, scale 2, 4x5 px, 30 frames, 7 bytes</figcaption></figure>"
            )
        );
        assert_eq!(lines.get(5), Some(&"<p>FAILED bad at scale 2: clipped</p>"));
        assert_eq!(lines.len(), 6);
    }

    #[test]
    fn the_inner_halfs_arguments_round_trip() {
        let inner = Inner {
            example: PathBuf::from("/e"),
            out: PathBuf::from("/o"),
            scales: vec![1, 2],
            flow: Some(PathBuf::from("/f.toml")),
            tour: true,
            gpu: true,
            background: Some("#28365a".to_owned()),
            icon_theme: Some("Papirus".to_owned()),
            work: PathBuf::from("/run/media.x"),
            target: PathBuf::from("/t/debug"),
            host_path: "/bin:/usr/bin".to_owned(),
            host_data_dirs: "/share:/other".to_owned(),
        };
        let args: Vec<String> = inner
            .args()
            .iter()
            .skip(1)
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        let back = Inner::parse(&args).expect("parsed");
        assert_eq!(back.example, inner.example);
        assert_eq!(back.scales, vec![1, 2]);
        assert_eq!(back.flow, inner.flow);
        assert!(back.tour);
        assert_eq!(back.background, inner.background);
        assert_eq!(back.icon_theme, inner.icon_theme);
        assert_eq!(back.work, inner.work);
        assert_eq!(back.host_path, inner.host_path);
        assert_eq!(back.host_data_dirs, inner.host_data_dirs);
        assert!(Inner::parse(&[]).is_err());
        assert!(Inner::parse(&args[..2]).is_err());
    }

    #[test]
    fn the_icon_roots_come_from_the_host_first_and_the_system_last() {
        let roots = icon_roots("/a:/b::");
        assert_eq!(&roots[..2], [PathBuf::from("/a"), PathBuf::from("/b")]);
        assert_eq!(roots.last(), Some(&PathBuf::from("/usr/share")));
        assert!(roots.contains(&PathBuf::from("/run/current-system/sw/share")));
    }

    #[test]
    fn a_theme_no_root_has_is_missing() {
        let root = tempfile::tempdir().unwrap();
        let theme = root.path().join("icons/Papirus");
        fs::create_dir_all(&theme).unwrap();
        // a directory without index.theme is not a theme
        assert_eq!(
            missing_icon_themes(&["Papirus"], &[root.path().to_path_buf()]),
            ["Papirus"]
        );
        fs::write(theme.join("index.theme"), "").unwrap();
        let roots = [PathBuf::from("/nonexistent"), root.path().to_path_buf()];
        assert_eq!(missing_icon_themes(&["Papirus"], &roots), [] as [&str; 0]);
        assert_eq!(
            missing_icon_themes(&["Papirus", "Adwaita"], &roots),
            ["Adwaita"]
        );
    }

    #[test]
    fn the_clean_environment_names_only_what_the_run_needs() {
        let inner = Inner {
            example: PathBuf::from("/e"),
            out: PathBuf::from("/o"),
            scales: vec![1],
            flow: None,
            tour: false,
            gpu: false,
            background: None,
            icon_theme: None,
            work: PathBuf::from("/run/media.x"),
            target: PathBuf::from("/t/debug"),
            host_path: "/bin".to_owned(),
            host_data_dirs: String::new(),
        };
        let env = clean_env(
            &inner,
            Path::new("/run/f/fonts.conf"),
            Path::new("/run/user/1"),
        );
        let get = |key: &str| {
            env.iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.to_string_lossy().into_owned())
        };
        assert_eq!(
            get("PATH").as_deref(),
            Some("/run/media.x/bin:/t/debug:/bin")
        );
        assert_eq!(get("HOME").as_deref(), Some("/run/media.x/home"));
        assert_eq!(get("XDG_DATA_DIRS").as_deref(), Some("/run/media.x/share"));
        assert_eq!(get("NOSYSBASHRC").as_deref(), Some("1"));
        assert_eq!(get("USER").as_deref(), Some("demo"));
        assert_eq!(
            get("HEADLESS_FAKES_BIN").as_deref(),
            Some("/t/debug/headless-fakes")
        );
        assert_eq!(get("FONTCONFIG_FILE").as_deref(), Some("/run/f/fonts.conf"));
        // nothing of the host's display or session
        for key in [
            "WAYLAND_DISPLAY",
            "DISPLAY",
            "DBUS_SESSION_BUS_ADDRESS",
            "XDG_SESSION_ID",
        ] {
            assert_eq!(get(key), None, "{key}");
        }
    }
}
