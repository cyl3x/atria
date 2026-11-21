//! What the lock's service tests share: a fake logind that finds the session and hands out
//! inhibitors, a poll, and a directory of fake helpers and PAM services.

use std::fs;
use std::ops::Deref;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use atria_headless_fakes::logind::Logind;
use atria_lock::MethodSpec;
use atria_test_support::PrivateBus;
use tempfile::TempDir;
use tokio::time::timeout;

/// A wait that should end fails instead of hanging.
pub(crate) const PATIENCE: Duration = Duration::from_secs(60);

/// The shared fake logind: it finds the session of a pid and hands out inhibitors, whose release
/// the test sees.
pub(crate) struct FakeLogind {
    logind: Logind,
}

impl Deref for FakeLogind {
    type Target = Logind;

    fn deref(&self) -> &Logind {
        &self.logind
    }
}

impl FakeLogind {
    pub(crate) async fn start(bus: &PrivateBus) -> Self {
        Self::start_with(bus, false).await
    }

    /// With `outside`, this process is in no session: a shell run as a systemd user service.
    pub(crate) async fn start_with(bus: &PrivateBus, outside: bool) -> Self {
        let (logind, _lines) = Logind::start(&bus.address, Logind::permissive())
            .await
            .unwrap();
        if outside {
            logind.set_outside().await;
        }
        Self { logind }
    }

    /// Waits until the service is connected: it takes the inhibitor last, a delay inhibitor of
    /// sleep.
    pub(crate) async fn connected(&self) {
        until_true(|| self.taken() > 0).await;
        let held = self.held();
        let (what, who, why, mode) = &held[0];
        assert_eq!(
            (what.as_str(), who.as_str(), mode.as_str()),
            ("sleep", "atria", "delay")
        );
        assert_ne!(why, "");
    }

    /// Whether the inhibitor `index` (from 0) was let go.
    pub(crate) fn released_at(&self, index: usize) -> bool {
        Logind::released(self, index as u64 + 1)
    }
}

/// Polls `done` until it holds, failing the test after [`PATIENCE`].
pub(crate) async fn until_true(mut done: impl FnMut() -> bool) {
    timeout(PATIENCE, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("never happened");
}

/// A directory with the PAM service files of the methods and a helper that runs one script per
/// method: the script `<service>.sh` of the directory, with the helper's own arguments.
pub(crate) struct Methods {
    dir: TempDir,
}

impl Methods {
    pub(crate) fn new() -> Self {
        let methods = Self {
            dir: TempDir::new().unwrap(),
        };
        fs::create_dir(methods.path("pam.d")).unwrap();
        // the pid it records is the script's: the helper execs it
        let helper = methods.path("atria-lock-auth");
        fs::write(
            &helper,
            format!(
                "#!/bin/sh\nD={}\nfor a; do last=$a; done\necho $$ >> $D/start.$last\n\
                 exec /bin/sh $D/$last.sh \"$@\"\n",
                methods.dir.path().display()
            ),
        )
        .unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        methods
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub(crate) fn helper(&self) -> PathBuf {
        self.path("atria-lock-auth")
    }

    pub(crate) fn service_dirs(&self) -> Vec<PathBuf> {
        vec![self.path("pam.d")]
    }

    /// Installs the PAM service `service` and the script its helper runs. In the script `$D` is
    /// the directory for what it records.
    pub(crate) fn install(&self, service: &str, script: &str) {
        fs::write(self.path("pam.d").join(service), "").unwrap();
        fs::write(
            self.path(&format!("{service}.sh")),
            format!("D={}\nexport D\n{script}\n", self.dir.path().display()),
        )
        .unwrap();
    }

    /// The method `id` on the service of the same name, `passive` or not.
    pub(crate) fn spec(id: &str, passive: bool) -> MethodSpec {
        MethodSpec {
            id: id.to_owned(),
            label: id.to_owned(),
            passive,
            service: id.to_owned(),
        }
    }

    /// What the script `service` recorded in the file `name`.
    pub(crate) fn recorded(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    /// How often the helper of `service` was started.
    pub(crate) fn starts(&self, service: &str) -> usize {
        self.recorded(&format!("start.{service}")).lines().count()
    }

    /// The pids of the helpers of `service`, in the order they started.
    pub(crate) fn pids(&self, service: &str) -> Vec<u32> {
        self.recorded(&format!("start.{service}"))
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }
}

/// The typed script of a password that is `right`: it asks `Password: `, and says why on a refusal.
pub(crate) const PASSWORD: &str = "echo 'prompt hidden Password: '\nread p\n\
     [ \"$p\" = right ] && exit 0\necho 'error The password is wrong'\nexit 1";

/// The start of a typed script: the question, and the answer it reads into `$p`.
pub(crate) const ASK: &str = "echo 'prompt hidden Password: '\nread p\n";

/// Whether a process is gone, or only a zombie.
pub(crate) fn gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
        || fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| stat.contains(") Z "))
}
