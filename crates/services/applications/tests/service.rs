//! The service on the actor runtime against fixture directories, a recording starter and count
//! files in a temporary directory: nothing of the machine's applications, state or systemd is
//! touched. Each test runs on a `LocalSet`, where actors run.

// so clippy's allowances for tests (clippy.toml) cover the helpers too
#![cfg(test)]

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use atria_applications::{
    Applications, ApplicationsConfig, ApplicationsState, ApplicationsView, Backends, EntryFor,
    Invocation, Launch, RecordLaunch, Recorded, Starter,
};
use atria_core::actor::{Demand, DemandOf};
use atria_test_support::{Running, until};
use tokio::task::LocalSet;

macro_rules! local {
    ($body:expr) => {
        LocalSet::new().run_until($body).await
    };
}

struct Fixture {
    directory: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        fs::create_dir(directory.path().join("applications")).unwrap();
        let fixture = Self { directory };
        fixture.write(
            "editor.desktop",
            "Editor",
            "Exec=editor %F\nActions=window;\n\n[Desktop Action window]\nName=New Window\nExec=editor --window\n",
        );
        fixture
    }

    fn applications(&self) -> PathBuf {
        self.directory.path().join("applications")
    }

    fn state_file(&self) -> PathBuf {
        self.directory
            .path()
            .join("state")
            .join("applications.json")
    }

    fn launches_file(&self) -> PathBuf {
        self.directory.path().join("state").join("launches.json")
    }

    fn write(&self, file: &str, name: &str, rest: &str) {
        let content = format!("[Desktop Entry]\nType=Application\nName={name}\n{rest}");
        fs::write(self.applications().join(file), content).unwrap();
    }

    fn backends(&self) -> Backends {
        Backends {
            applications: vec![self.applications()],
            state_file: Some(self.state_file()),
            launches_file: Some(self.launches_file()),
            ..Backends::default()
        }
    }

    fn start(&self) -> (Running<Applications>, Recorded) {
        let (starter, recorded) = Starter::recording();
        let config = ApplicationsConfig::new(self.backends(), starter);
        (Running::start(config), recorded)
    }
}

fn names(state: &ApplicationsState) -> Vec<&str> {
    state
        .applications
        .iter()
        .map(|application| application.name.as_str())
        .collect()
}

/// What the windows want: the list read (`applications`), or a call of `LaunchSearch.search`
/// (`launch_search`), which reads it too.
fn wanting(applications: bool, launch_search: bool) -> DemandOf<Applications> {
    let mut demand = Demand::default();
    if applications || launch_search {
        demand = demand.read(ApplicationsView::APPLICATIONS);
    }
    demand
}

fn launch(running: &Running<Applications>, id: &str, action: &str, token: Option<&str>) {
    running.mailbox.act(Launch {
        application_id: id.to_owned(),
        action_id: action.to_owned(),
        token: token.map(str::to_owned),
    });
}

fn record_launch(running: &Running<Applications>, source: &str, id: &str) {
    running.mailbox.act(RecordLaunch {
        source: source.to_owned(),
        item_id: id.to_owned(),
    });
}

fn launches_of_first(state: &ApplicationsState) -> Option<u32> {
    state
        .applications
        .first()
        .map(|application| application.launches)
}

/// Waits until `file` holds `text`: a count is written on a call of its own after it is shown.
async fn until_written(file: &std::path::Path, text: &str) {
    for _ in 0..500 {
        if fs::read_to_string(file).is_ok_and(|content| content.contains(text)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "{} never held {text}: {:?}",
        file.display(),
        fs::read_to_string(file)
    );
}

#[tokio::test]
async fn nothing_is_read_until_the_applications_are_wanted() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, _recorded) = fixture.start();
        running.until_available().await;
        assert_eq!(running.snapshot.borrow().applications.len(), 0);

        running.mailbox.demand(wanting(true, false));
        let state = until(&mut running.snapshot, |state| {
            !state.applications.is_empty()
        })
        .await;
        assert_eq!(names(&state), ["Editor"]);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_file_added_while_wanted_appears_and_one_removed_goes() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, _recorded) = fixture.start();
        running.mailbox.demand(wanting(true, false));
        until(&mut running.snapshot, |state| names(state) == ["Editor"]).await;

        fixture.write("browser.desktop", "Browser", "Exec=browser\n");
        until(&mut running.snapshot, |state| {
            names(state) == ["Browser", "Editor"]
        })
        .await;

        fs::remove_file(fixture.applications().join("editor.desktop")).unwrap();
        until(&mut running.snapshot, |state| names(state) == ["Browser"]).await;
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_file_in_a_new_subdirectory_is_followed_too() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, _recorded) = fixture.start();
        running.mailbox.demand(wanting(true, false));
        until(&mut running.snapshot, |state| names(state) == ["Editor"]).await;

        fs::create_dir(fixture.applications().join("kde")).unwrap();
        fixture.write("kde/dolphin.desktop", "Dolphin", "Exec=dolphin\n");
        until(&mut running.snapshot, |state| {
            names(state) == ["Dolphin", "Editor"]
        })
        .await;
        // the subdirectory is watched now: a change inside it is seen
        fixture.write("kde/konsole.desktop", "Konsole", "Exec=konsole\n");
        until(&mut running.snapshot, |state| {
            names(state) == ["Dolphin", "Editor", "Konsole"]
        })
        .await;
        running.shutdown().await;
    });
}

#[tokio::test]
async fn nothing_is_followed_while_unwanted_and_wanting_again_reads_anew() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, _recorded) = fixture.start();
        running.mailbox.demand(wanting(true, false));
        until(&mut running.snapshot, |state| names(state) == ["Editor"]).await;

        running.mailbox.demand(wanting(false, false));
        running.settled().await;
        // the list stays as it was last read; a change is not seen
        fixture.write("browser.desktop", "Browser", "Exec=browser\n");
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(names(&running.snapshot.borrow()), ["Editor"]);

        running.mailbox.demand(wanting(true, false));
        until(&mut running.snapshot, |state| {
            names(state) == ["Browser", "Editor"]
        })
        .await;
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_burst_of_changes_is_one_read() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, _recorded) = fixture.start();
        running.mailbox.demand(wanting(true, false));
        until(&mut running.snapshot, |state| names(state) == ["Editor"]).await;

        for number in 0..10 {
            fixture.write(
                &format!("app{number}.desktop"),
                &format!("App {number}"),
                "Exec=app\n",
            );
        }
        // the next state published is the whole burst, none with only some of the files
        running.snapshot.changed().await.unwrap();
        assert_eq!(running.snapshot.borrow().applications.len(), 11);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_launch_hands_its_activation_token_to_the_starter() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, recorded) = fixture.start();
        running.mailbox.demand(wanting(true, false));
        until(&mut running.snapshot, |state| {
            !state.applications.is_empty()
        })
        .await;

        launch(&running, "editor.desktop", "", Some("token-1"));
        launch(&running, "editor.desktop", "", None);
        until(&mut running.snapshot, |state| {
            launches_of_first(state) == Some(2)
        })
        .await;
        let mut tokens = recorded.tokens();
        tokens.sort();
        assert_eq!(tokens, [None, Some("token-1".to_owned())]);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_launch_goes_to_the_starter_and_is_counted_in_the_file() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, recorded) = fixture.start();
        running.mailbox.demand(wanting(true, false));
        until(&mut running.snapshot, |state| {
            !state.applications.is_empty()
        })
        .await;

        launch(&running, "editor.desktop", "", None);
        launch(&running, "editor.desktop", "window", None);
        let state = until(&mut running.snapshot, |state| {
            launches_of_first(state) == Some(2)
        })
        .await;
        assert!(state.applications[0].last_launch > 0);
        let mut all = recorded.all();
        all.sort_by(|left, right| left.arguments.cmp(&right.arguments));
        assert_eq!(
            all,
            [
                Invocation {
                    program: "editor".to_owned(),
                    arguments: vec![],
                    directory: None
                },
                Invocation {
                    program: "editor".to_owned(),
                    arguments: vec!["--window".to_owned()],
                    directory: None
                },
            ]
        );
        // a service that starts later reads what was written
        until_written(&fixture.state_file(), r#""count":2"#).await;
        running.shutdown().await;
        let (mut again, _recorded) = fixture.start();
        again.mailbox.demand(wanting(true, false));
        let state = until(&mut again.snapshot, |state| !state.applications.is_empty()).await;
        assert_eq!(state.applications[0].launches, 2);
        again.shutdown().await;
    });
}

#[tokio::test]
async fn a_launch_needs_no_list_while_the_applications_are_unwanted() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, recorded) = fixture.start();
        running.until_available().await;

        launch(&running, "missing.desktop", "", None);
        launch(&running, "editor.desktop", "window", None);
        let state = until(&mut running.snapshot, |state| state.revision == 1).await;
        assert_eq!(state.applications.len(), 0, "no list was read for it");
        assert_eq!(
            recorded.all(),
            [Invocation {
                program: "editor".to_owned(),
                arguments: vec!["--window".to_owned()],
                directory: None
            }]
        );
        until_written(&fixture.state_file(), "editor.desktop").await;
        running.shutdown().await;

        // counted, so a service that starts later reads it
        let (mut again, _recorded) = fixture.start();
        again.mailbox.demand(wanting(true, false));
        let state = until(&mut again.snapshot, |state| !state.applications.is_empty()).await;
        assert_eq!(state.applications[0].launches, 1);
        again.shutdown().await;
    });
}

#[tokio::test]
async fn a_launch_that_cannot_happen_is_dropped() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, recorded) = fixture.start();
        running.mailbox.demand(wanting(true, false));
        until(&mut running.snapshot, |state| {
            !state.applications.is_empty()
        })
        .await;

        launch(&running, "missing.desktop", "", None);
        launch(&running, "editor.desktop", "no-such-action", None);
        // a launch that does happen after them shows the service is alive
        launch(&running, "editor.desktop", "", None);
        until(&mut running.snapshot, |state| {
            launches_of_first(state) == Some(1)
        })
        .await;
        assert_eq!(recorded.all().len(), 1);
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_count_file_that_cannot_be_understood_is_an_empty_history() {
    local!(async {
        let fixture = Fixture::new();
        fs::create_dir(fixture.state_file().parent().unwrap()).unwrap();
        fs::write(fixture.state_file(), "{ broken").unwrap();
        let (mut running, _recorded) = fixture.start();
        running.mailbox.demand(wanting(true, false));
        let state = until(&mut running.snapshot, |state| {
            !state.applications.is_empty()
        })
        .await;
        assert_eq!(state.applications[0].launches, 0);
        launch(&running, "editor.desktop", "", None);
        until(&mut running.snapshot, |state| {
            launches_of_first(state) == Some(1)
        })
        .await;
        until_written(&fixture.state_file(), "editor.desktop").await;
        running.shutdown().await;
    });
}

#[tokio::test]
async fn launch_search_wants_the_applications_too_and_both_wishes_count() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, _recorded) = fixture.start();
        running.mailbox.demand(wanting(false, true));
        until(&mut running.snapshot, |state| names(state) == ["Editor"]).await;

        // still followed while one of the two wishes remains
        running.mailbox.demand(wanting(true, true));
        running.mailbox.demand(wanting(true, false));
        fixture.write("browser.desktop", "Browser", "Exec=browser\n");
        until(&mut running.snapshot, |state| {
            names(state) == ["Browser", "Editor"]
        })
        .await;

        // reads run in order: one that has seen this file has finished the ones before it
        fixture.write("last.desktop", "Last", "Exec=last\n");
        until(&mut running.snapshot, |state| {
            names(state) == ["Browser", "Editor", "Last"]
        })
        .await;
        running.mailbox.demand(wanting(false, false));
        running.settled().await;
        fixture.write("mail.desktop", "Mail", "Exec=mail\n");
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(
            names(&running.snapshot.borrow()),
            ["Browser", "Editor", "Last"]
        );
        running.shutdown().await;
    });
}

#[tokio::test]
async fn a_start_of_an_item_is_counted_in_the_launches_file_and_read_back() {
    local!(async {
        let fixture = Fixture::new();
        let (mut running, _recorded) = fixture.start();
        running.until_available().await;
        let before = running.snapshot.borrow().revision;

        record_launch(&running, "code", "/p/platform");
        // an application's start is counted by its launch: ignored here, so it changes nothing
        record_launch(&running, "applications", "editor.desktop");
        record_launch(&running, "code", "/p/platform");
        let state = until(&mut running.snapshot, |state| state.revision == before + 2).await;
        assert_eq!(state.revision, before + 2);
        until_written(&fixture.launches_file(), r#""count":2"#).await;
        running.shutdown().await;

        let written = fs::read_to_string(fixture.launches_file()).unwrap();
        assert!(written.contains("/p/platform"), "{written}");
        assert!(!written.contains("editor.desktop"), "{written}");
        assert!(!fixture.state_file().exists());

        let (mut again, _recorded) = fixture.start();
        again.until_available().await;
        record_launch(&again, "code", "/p/platform");
        until(&mut again.snapshot, |state| state.revision == 1).await;
        until_written(&fixture.launches_file(), r#""count":3"#).await;
        again.shutdown().await;
    });
}

#[tokio::test]
async fn an_entry_answers_while_it_is_asked_and_follows_a_directory_that_changes() {
    local!(async {
        // the directory is a link, as a profile on NixOS is: its modification time never changes
        let fixture = Fixture::new();
        let root = fixture.directory.path();
        let before = root.join("before");
        let after = root.join("after");
        fs::create_dir(&before).unwrap();
        fs::create_dir(&after).unwrap();
        fs::write(
            after.join("late.desktop"),
            "[Desktop Entry]\nType=Application\nName=Late\nExec=late\nStartupWMClass=Late-Class\n",
        )
        .unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&before, &link).unwrap();
        let (starter, _recorded) = Starter::recording();
        let backends = Backends {
            applications: vec![link.clone()],
            ..Backends::default()
        };
        let mut running =
            Running::<Applications>::start(ApplicationsConfig::new(backends, starter));
        let ask = |app_id: &str| EntryFor {
            app_id: app_id.to_owned(),
        };
        let asking = |app_ids: &[&str]| {
            app_ids.iter().fold(Demand::default(), |demand, app_id| {
                demand.query(ask(app_id))
            })
        };

        running.mailbox.demand(asking(&["late-class"]));
        let answered = until(&mut running.snapshot, |snapshot| {
            snapshot.answer_of(&ask("late-class")).is_some()
        })
        .await;
        assert_eq!(
            answered
                .answer_of(&ask("late-class"))
                .map(|entry| entry.name.as_str()),
            Some(""),
            "no entry yet"
        );

        // the profile switches; the next lookup finds out, and the answer asked before is asked
        // again
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&after, &link).unwrap();
        running.mailbox.demand(asking(&["late-class", "other"]));
        until(&mut running.snapshot, |snapshot| {
            snapshot
                .answer_of(&ask("late-class"))
                .is_some_and(|entry| entry.name == "Late")
        })
        .await;
        running.shutdown().await;
    });
}
