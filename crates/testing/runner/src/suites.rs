//! Which test binaries make the suites, found through cargo, and which tests each lists.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::Error;

/// Test binaries that are suites besides the `e2e` of `atria` and every `headless*`: the ones
/// `checks.e2e` in flake.nix lists under other names.
const ALSO: [&str; 1] = ["atria-protocols:gamma"];
/// Suites that run before the session's fakes start, which would show them their own tray items.
const WITHOUT_FAKES: [&str; 1] = ["atria-tray:headless"];
/// Suites that run after every other: the lock test adds and removes outputs.
const LAST: [&str; 1] = ["lock-shell:headless"];

/// Where in a run a suite goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Phase {
    /// In a session with no fakes.
    WithoutFakes,
    WithFakes,
    Last,
}

/// An integration-test binary that holds end-to-end tests.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Suite {
    /// `package:target`, as flake.nix names it.
    pub id: String,
    pub exe: PathBuf,
    /// The package's directory, where the test runs.
    pub dir: PathBuf,
}

impl Suite {
    pub fn phase(&self) -> Phase {
        if WITHOUT_FAKES.contains(&self.id.as_str()) {
            Phase::WithoutFakes
        } else if LAST.contains(&self.id.as_str()) {
            Phase::Last
        } else {
            Phase::WithFakes
        }
    }
}

/// A test target of a workspace package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub package: String,
    pub name: String,
    pub manifest: PathBuf,
}

impl Target {
    pub fn id(&self) -> String {
        format!("{}:{}", self.package, self.name)
    }

    /// Whether the suites are these by default.
    pub fn is_default(&self) -> bool {
        (self.package == "atria" && self.name == "e2e")
            || self.name.starts_with("headless")
            || ALSO.contains(&self.id().as_str())
    }

    /// Whether `--suite WORD` names it: by its id, its package or its target.
    pub fn is_named(&self, word: &str) -> bool {
        self.id() == word || self.package == word || self.name == word
    }
}

/// What the runner needs of `cargo metadata`.
#[derive(Debug, PartialEq, Eq)]
pub struct Workspace {
    pub root: PathBuf,
    pub target_dir: PathBuf,
    pub targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Metadata {
    workspace_root: PathBuf,
    target_directory: PathBuf,
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    targets: Vec<CargoTarget>,
}

#[derive(Deserialize)]
struct CargoTarget {
    name: String,
    kind: Vec<String>,
}

pub fn parse_metadata(json: &str) -> Result<Workspace, Error> {
    let metadata: Metadata = serde_json::from_str(json)
        .map_err(|error| Error::new(format!("cargo metadata: {error}")))?;
    let mut targets = Vec::new();
    for package in metadata.packages {
        for target in package.targets {
            if target.kind.iter().any(|kind| kind == "test") {
                targets.push(Target {
                    package: package.name.clone(),
                    name: target.name,
                    manifest: package.manifest_path.clone(),
                });
            }
        }
    }
    Ok(Workspace {
        root: metadata.workspace_root,
        target_dir: metadata.target_directory,
        targets,
    })
}

/// The workspace of a `--bins` file: its targets, with the file's directory as root and target
/// directory (where the run keeps its artefacts).
pub fn prebuilt(file: &Path) -> Result<Workspace, Error> {
    let text = std::fs::read_to_string(file)
        .map_err(|error| Error::new(format!("{}: {error}", file.display())))?;
    let dir = file
        .canonicalize()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    Ok(Workspace {
        root: dir.clone(),
        target_dir: dir,
        targets: parse_bins(&text)?.0,
    })
}

pub fn metadata() -> Result<Workspace, Error> {
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| Error::new(format!("running cargo metadata: {error}")))?;
    if !output.status.success() {
        return Err(Error::new("cargo metadata failed"));
    }
    parse_metadata(&String::from_utf8_lossy(&output.stdout))
}

/// The targets a run takes: the ones `names` pick out of every test target, or the default suites.
pub fn select(targets: &[Target], names: &[String]) -> Vec<Target> {
    targets
        .iter()
        .filter(|target| {
            if names.is_empty() {
                target.is_default()
            } else {
                names.iter().any(|word| target.is_named(word))
            }
        })
        .cloned()
        .collect()
}

/// Test executables by the `(manifest, target)` that built each.
type Artifacts = BTreeMap<(PathBuf, String), PathBuf>;

/// The prebuilt suites of a `--bins` file: one line per test binary of tab-separated package,
/// target, executable and package directory.
pub fn parse_bins(text: &str) -> Result<(Vec<Target>, Artifacts), Error> {
    let mut targets = Vec::new();
    let mut artifacts = Artifacts::new();
    for (number, line) in text
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.is_empty())
    {
        let fields: Vec<&str> = line.split('\t').collect();
        let [package, name, exe, dir] = fields[..] else {
            return Err(Error::new(format!(
                "line {}: expected package, target, executable and directory",
                number + 1
            )));
        };
        let manifest = Path::new(dir).join("Cargo.toml");
        artifacts.insert((manifest.clone(), name.to_owned()), PathBuf::from(exe));
        targets.push(Target {
            package: package.to_owned(),
            name: name.to_owned(),
            manifest,
        });
    }
    Ok((targets, artifacts))
}

#[derive(Deserialize)]
struct Message {
    reason: String,
    #[serde(default)]
    manifest_path: Option<PathBuf>,
    #[serde(default)]
    target: Option<MessageTarget>,
    #[serde(default)]
    profile: Option<Profile>,
    #[serde(default)]
    executable: Option<PathBuf>,
}

#[derive(Deserialize)]
struct MessageTarget {
    name: String,
    kind: Vec<String>,
}

#[derive(Deserialize)]
struct Profile {
    test: bool,
}

/// The test executables in `cargo test --no-run --message-format=json`'s output, by the
/// `(manifest, target)` that built each.
pub fn parse_artifacts(output: &str) -> BTreeMap<(PathBuf, String), PathBuf> {
    let mut found = BTreeMap::new();
    for line in output.lines() {
        let Ok(message) = serde_json::from_str::<Message>(line) else {
            continue;
        };
        if message.reason != "compiler-artifact" {
            continue;
        }
        if let (Some(manifest), Some(target), Some(profile), Some(exe)) = (
            message.manifest_path,
            message.target,
            message.profile,
            message.executable,
        ) && profile.test
            && target.kind == ["test"]
        {
            found.insert((manifest, target.name), exe);
        }
    }
    found
}

/// The suites of `targets` whose executables `artifacts` names.
pub fn suites(
    targets: &[Target],
    artifacts: &BTreeMap<(PathBuf, String), PathBuf>,
) -> Result<Vec<Suite>, Error> {
    targets
        .iter()
        .map(|target| {
            let exe = artifacts
                .get(&(target.manifest.clone(), target.name.clone()))
                .ok_or_else(|| Error::new(format!("cargo built no binary for {}", target.id())))?;
            let dir = target
                .manifest
                .parent()
                .map_or_else(PathBuf::new, Path::to_path_buf);
            Ok(Suite {
                id: target.id(),
                exe: exe.clone(),
                dir,
            })
        })
        .collect()
}

/// The names in libtest's `--list --format terse` output.
pub fn parse_list(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .map(str::to_owned)
        .collect()
}

/// The ignored tests of a suite, as the binary lists them.
pub fn list(suite: &Suite) -> Result<Vec<String>, Error> {
    let output = Command::new(&suite.exe)
        .args(["--list", "--ignored", "--format", "terse"])
        .current_dir(&suite.dir)
        .env("CARGO_MANIFEST_DIR", &suite.dir)
        .stderr(Stdio::null())
        .output()
        .map_err(|error| Error::new(format!("listing {}: {error}", suite.id)))?;
    if !output.status.success() {
        return Err(Error::new(format!("{} would not list its tests", suite.id)));
    }
    Ok(parse_list(&String::from_utf8_lossy(&output.stdout)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(package: &str, name: &str) -> Target {
        Target {
            package: package.to_owned(),
            name: name.to_owned(),
            manifest: PathBuf::from(format!("/w/{package}/Cargo.toml")),
        }
    }

    #[test]
    fn libtests_list_has_the_tests_and_nothing_else() {
        let output = "a_first: test\nsome::module::second: test\na_bench: benchmark\n\n2 tests, 0 benchmarks\n";
        assert_eq!(parse_list(output), ["a_first", "some::module::second"]);
        assert_eq!(parse_list(""), Vec::<String>::new());
    }

    #[test]
    fn cargos_json_names_the_test_executables_only() {
        let output = [
            r#"{"reason":"compiler-artifact","manifest_path":"/w/atria/Cargo.toml","target":{"name":"e2e","kind":["test"]},"profile":{"test":true},"executable":"/t/deps/e2e-1"}"#,
            r#"{"reason":"compiler-artifact","manifest_path":"/w/atria/Cargo.toml","target":{"name":"atria","kind":["bin"]},"profile":{"test":false},"executable":"/t/atria"}"#,
            r#"{"reason":"compiler-artifact","manifest_path":"/w/atria/Cargo.toml","target":{"name":"atria","kind":["lib"]},"profile":{"test":false},"executable":null}"#,
            r#"{"reason":"build-script-executed","package_id":"x"}"#,
            "not json at all",
            r#"{"reason":"build-finished","success":true}"#,
        ]
        .join("\n");
        let found = parse_artifacts(&output);
        assert_eq!(found.len(), 1);
        assert_eq!(
            found.get(&(PathBuf::from("/w/atria/Cargo.toml"), "e2e".to_owned())),
            Some(&PathBuf::from("/t/deps/e2e-1"))
        );
    }

    #[test]
    fn a_bins_file_names_each_suite_with_its_binary_and_directory() {
        let text = "atria\te2e\t/b/e2e-1\t/w/atria\nlock-shell\theadless\t/b/h-2\t/w/examples/lock-shell\n\n";
        let (targets, artifacts) = parse_bins(text).expect("parses");
        let found = suites(&select(&targets, &[]), &artifacts).expect("suites");
        assert_eq!(found.len(), 2);
        assert_eq!(found[1].id, "lock-shell:headless");
        assert_eq!(found[1].exe, PathBuf::from("/b/h-2"));
        assert_eq!(found[1].dir, PathBuf::from("/w/examples/lock-shell"));
        assert!(parse_bins("atria\te2e\t/b/e2e-1\n").is_err());
    }

    #[test]
    fn a_missing_binary_is_an_error() {
        let targets = [target("atria", "e2e")];
        assert!(suites(&targets, &BTreeMap::new()).is_err());
    }

    #[test]
    fn the_default_suites_are_the_runtimes_e2e_and_every_headless() {
        let all = [
            target("atria", "e2e"),
            target("atria", "reference"),
            target("other", "e2e"),
            target("atria-sway", "headless"),
            target("lock-shell", "headless"),
            target("atria-protocols", "gamma"),
            target("atria-protocols", "capture_cost"),
        ];
        let ids: Vec<String> = select(&all, &[]).iter().map(Target::id).collect();
        assert_eq!(
            ids,
            [
                "atria:e2e",
                "atria-sway:headless",
                "lock-shell:headless",
                "atria-protocols:gamma"
            ]
        );
    }

    #[test]
    fn a_name_picks_by_id_package_or_target() {
        let all = [
            target("atria", "e2e"),
            target("atria-sway", "headless"),
            target("atria-audio", "headless"),
        ];
        let pick = |word: &str| -> Vec<String> {
            select(&all, &[word.to_owned()])
                .iter()
                .map(Target::id)
                .collect()
        };
        assert_eq!(pick("atria-sway:headless"), ["atria-sway:headless"]);
        assert_eq!(pick("atria-audio"), ["atria-audio:headless"]);
        assert_eq!(
            pick("headless"),
            ["atria-sway:headless", "atria-audio:headless"]
        );
        assert_eq!(pick("nothing"), Vec::<String>::new());
    }

    #[test]
    fn the_phases_order_the_tray_first_and_the_lock_last() {
        let suite = |id: &str| Suite {
            id: id.to_owned(),
            exe: PathBuf::new(),
            dir: PathBuf::new(),
        };
        assert!(suite("atria-tray:headless").phase() < suite("atria:e2e").phase());
        assert!(suite("atria:e2e").phase() < suite("lock-shell:headless").phase());
    }

    #[test]
    fn the_default_selection_covers_what_flake_nix_runs() {
        let flake = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../flake.nix");
        let Ok(text) = std::fs::read_to_string(flake) else {
            return;
        };
        let block = text
            .split("e2eTests = {")
            .nth(1)
            .and_then(|rest| rest.split("\n      };").next())
            .expect("flake.nix lists e2eTests");
        let listed: Vec<&str> = block
            .split('"')
            .skip(1)
            .step_by(2)
            .filter(|word| word.contains(':'))
            .collect();
        assert_ne!(listed.len(), 0);
        for id in listed {
            let (package, name) = id.split_once(':').expect("package:target");
            assert!(
                target(package, name).is_default(),
                "{id} is not a default suite"
            );
        }
    }
}
