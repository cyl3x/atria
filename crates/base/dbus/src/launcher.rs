//! Starting applications: [`Launcher`].

use std::{
    ffi::{OsStr, OsString},
    io,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    pin::Pin,
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};

use futures_core::Stream;
use tokio::{process::Child, sync::OnceCell};
use zbus::{Connection, OwnedObjectPath, OwnedVariant, Variant, proxy::CacheProperties};
use zbus_systemd::systemd1::{JobRemovedStream, ManagerProxy};

use crate::{absent, timed_out};

/// How long connecting to the session bus and the user manager's answer to the scope's request
/// get together.
const MANAGER_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a held program waits for its scope's start job to end once the manager has accepted
/// it, at most: D-Bus's default reply timeout. The job is under way and will move the program, so
/// this only bounds a manager that never reports.
const JOB_TIMEOUT: Duration = Duration::from_secs(25);

/// Longest escaped name in a scope's name; unit names are limited to 256 bytes.
const NAME_BYTES: usize = 192;

/// What a launched program doesn't inherit: the variables the shell's own systemd unit sets for
/// itself (notification socket, watchdog, socket activation, invocation, journal stream,
/// memory pressure). A program holding them could talk to the unit's manager as the shell.
const UNIT_VARIABLES: [&str; 12] = [
    "NOTIFY_SOCKET",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "LISTEN_PID",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "SYSTEMD_EXEC_PID",
    "MANAGERPID",
    "MEMORY_PRESSURE_WATCH",
    "MEMORY_PRESSURE_WRITE",
];

/// The variables that carry a startup notification: the token the compositor placed the launch
/// with, under the name of the xdg-activation protocol and under the older one.
const STARTUP_VARIABLES: [&str; 2] = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"];

/// Holds a program until it is in its scope: `sh -c HOLD program args…` waits until the launcher
/// closes its stdin, then becomes the program, with the same pid and stdin on `/dev/null`.
const HOLD: &str = r#"read -r go; exec "$0" "$@" </dev/null"#;

/// Starts applications the user asked for, so that they outlive the service that started them.
///
/// A program starts in a process group of its own, with stdin, stdout and stderr on `/dev/null`
/// and the caller's environment; `program` is looked up in the caller's `PATH`, and its
/// arguments are passed as they are, so they need no quoting. Under systemd the program is held
/// before it runs until the user manager has moved it into a transient scope,
/// `app-atria-<program>-<pid>.scope` (`<application>` for [`launch_application`](Self::launch_application),
/// an application's desktop file id without `.desktop`), the way XDG launchers do, so neither it
/// nor anything it starts is ever in the caller's cgroup, and all of it survives a restart of the
/// shell's own unit. The scope continues when the kernel's OOM killer takes one of its processes
/// (`OOMPolicy=continue`), instead of stopping every process of the application. Its description
/// names the application only, never the arguments. The connection to the session bus is made by
/// the first launch.
///
/// A program doesn't inherit the variables of the shell's own unit (`NOTIFY_SOCKET`,
/// `WATCHDOG_*`, `LISTEN_*`, `INVOCATION_ID`, `JOURNAL_STREAM`, `SYSTEMD_EXEC_PID`, `MANAGERPID`,
/// `MEMORY_PRESSURE_*`); the rest of the caller's environment it keeps, except the startup
/// notification: a program gets `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID` only from
/// [`with_activation_token`](Self::with_activation_token), never the caller's own, which belongs
/// to the launch that started the caller.
///
/// Use it for an application. For a command whose output or exit the service needs, use
/// `atria_core::Process`, which reads the output to its end and kills the whole process group
/// on a timeout.
///
/// Without a user manager, when it refuses, or when it doesn't answer within two seconds, the
/// program runs in the caller's cgroup: a launch never fails for that. Once the manager has
/// accepted the scope, the program stays held until the scope's start job has ended, at most 25
/// seconds; a job that didn't end in `done` or in time also leaves it in the caller's cgroup. It
/// logs at debug level when there is no user manager to ask, and a warning when one refused,
/// didn't answer or didn't finish the job.
#[derive(Debug, Clone)]
pub struct Launcher {
    scopes: Scopes,
    activation_token: Option<Arc<str>>,
}

/// Where a launcher puts a program: a scope of the user's systemd manager, or nowhere.
#[derive(Debug, Clone)]
enum Scopes {
    /// The session bus, connected by the first launch.
    UserManager {
        bus: Arc<OnceCell<Connection>>,
        timeouts: Timeouts,
    },
    Off,
}

/// How long a launch waits for the user manager.
#[derive(Debug, Clone, Copy)]
struct Timeouts {
    /// For connecting and the manager's answer to the request.
    manager: Duration,
    /// For the start job's end, once the manager has accepted the request.
    job: Duration,
}

/// An application that was started; see [`Launcher::launch`].
#[derive(Debug)]
pub struct Launched {
    child: Child,
}

impl Launched {
    /// The process id the application started with.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.child.id()
    }

    /// Waits for the application to end. A launch that is dropped instead leaves the reaping to
    /// tokio, so nothing lingers as a zombie either way.
    ///
    /// # Errors
    ///
    /// The operating system's error when waiting failed.
    pub async fn wait(mut self) -> io::Result<ExitStatus> {
        self.child.wait().await
    }
}

impl Launcher {
    /// A launcher that puts programs into scopes of the user's systemd manager.
    #[must_use]
    pub fn user() -> Self {
        Self {
            scopes: Scopes::UserManager {
                bus: Arc::default(),
                timeouts: Timeouts {
                    manager: MANAGER_TIMEOUT,
                    job: JOB_TIMEOUT,
                },
            },
            activation_token: None,
        }
    }

    /// A launcher that leaves programs in the caller's cgroup and never touches the bus; for
    /// tests, which must not create units in the user's systemd.
    #[must_use]
    pub fn without_scopes() -> Self {
        Self {
            scopes: Scopes::Off,
            activation_token: None,
        }
    }

    /// The same launcher, whose programs get `token`, an xdg-activation token, as
    /// `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID`: the application hands it to the
    /// compositor with its first window, which is then placed where the user was (sway: on the
    /// workspace that was focused when the token was made), and a running application it is
    /// started for uses it to raise its window. `None` removes the variables, as every launcher
    /// does without a token. The scopes' connection is shared with `self`.
    #[must_use]
    pub fn with_activation_token(&self, token: Option<String>) -> Self {
        Self {
            activation_token: token.map(Arc::from),
            ..self.clone()
        }
    }

    /// Starts `program` with `arguments` and returns once it is started and, under systemd,
    /// moved into its scope; it never waits for the application to end.
    ///
    /// # Errors
    ///
    /// The operating system's error when the program couldn't be started: it isn't there, or
    /// isn't executable.
    pub async fn launch<P, I, A>(&self, program: P, arguments: I) -> io::Result<Launched>
    where
        P: AsRef<OsStr>,
        I: IntoIterator<Item = A>,
        A: AsRef<OsStr>,
    {
        self.start(None, None, program.as_ref(), arguments).await
    }

    /// [`launch`](Self::launch) for an application's `Exec` line: `application` is its desktop
    /// file id without `.desktop`, which names the scope (`app-atria-<application>-<pid>.scope`)
    /// the way xdg-desktop-portal expects to find the application from, and `directory` is the
    /// working directory when the entry has one.
    ///
    /// # Errors
    ///
    /// The operating system's error when the program couldn't be started: it isn't there, isn't
    /// executable, or `directory` isn't a directory.
    pub async fn launch_application<P, I, A>(
        &self,
        application: &str,
        directory: Option<&Path>,
        program: P,
        arguments: I,
    ) -> io::Result<Launched>
    where
        P: AsRef<OsStr>,
        I: IntoIterator<Item = A>,
        A: AsRef<OsStr>,
    {
        self.start(Some(application), directory, program.as_ref(), arguments)
            .await
    }

    async fn start<I, A>(
        &self,
        application: Option<&str>,
        directory: Option<&Path>,
        program: &OsStr,
        arguments: I,
    ) -> io::Result<Launched>
    where
        I: IntoIterator<Item = A>,
        A: AsRef<OsStr>,
    {
        let arguments: Vec<OsString> = arguments
            .into_iter()
            .map(|argument| argument.as_ref().to_owned())
            .collect();
        let token = self.activation_token.as_deref();
        let Scopes::UserManager { bus, timeouts } = &self.scopes else {
            let mut command = tokio::process::Command::new(program);
            command.args(&arguments).stdin(Stdio::null());
            return spawn(command, directory, token).await;
        };
        // a program the held shell can't run would fail after the launch returned, unseen
        let path = directory.map_or_else(|| PathBuf::from(program), |dir| dir.join(program));
        let has_slash = program.as_bytes().contains(&b'/');
        let runnable = atria_core::spawn_blocking(move || is_runnable(&path, has_slash)).await;
        if !runnable.unwrap_or(false) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is no executable file", program.to_string_lossy()),
            ));
        }
        let mut command = tokio::process::Command::new("sh");
        command
            .args([OsStr::new("-c"), OsStr::new(HOLD), program])
            .args(&arguments)
            .stdin(Stdio::piped());
        let mut launched = spawn(command, directory, token).await?;
        let hold = launched.child.stdin.take();
        if let Some(pid) = launched.id() {
            let label = application.map_or_else(
                || {
                    Path::new(program)
                        .file_name()
                        .unwrap_or(program)
                        .to_string_lossy()
                        .into_owned()
                },
                str::to_owned,
            );
            match move_to_scope(bus, *timeouts, &label, pid).await {
                Ok(()) => {}
                Err(ScopeError::Bus(error)) if no_user_manager(&error) => {
                    tracing::debug!(program = %label, %error, "no user manager: the program runs in the shell's cgroup");
                }
                Err(error) => tracing::warn!(
                    program = %label,
                    %error,
                    "no scope for the program: it runs in the shell's cgroup"
                ),
            }
        }
        drop(hold);
        Ok(launched)
    }
}

/// Whether `error` says there is no user manager to ask: no session bus, or nobody owns
/// systemd's name on it. Any other error is a manager that refused.
fn no_user_manager(error: &zbus::Error) -> bool {
    absent(error)
        || matches!(error, zbus::Error::Address(_) | zbus::Error::InputOutput(_))
            && !timed_out(error)
}

/// Removes the variables of the shell's own systemd unit from `command`'s environment, so a
/// program the shell starts doesn't take them for its own: with `NOTIFY_SOCKET` it could report
/// readiness or a watchdog ping as the shell.
///
/// Only the command's environment changes; the process's own stays, as the shell's watchdog
/// reads it.
pub fn clear_unit_environment(command: &mut tokio::process::Command) {
    for variable in UNIT_VARIABLES {
        command.env_remove(variable);
    }
}

/// Starts `command` in a process group of its own, with its output dropped.
async fn spawn(
    mut command: tokio::process::Command,
    directory: Option<&Path>,
    activation_token: Option<&str>,
) -> io::Result<Launched> {
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    clear_unit_environment(&mut command);
    for variable in STARTUP_VARIABLES {
        match activation_token {
            Some(token) => command.env(variable, token),
            None => command.env_remove(variable),
        };
    }
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    let child = atria_core::spawn_child(command).await?;
    Ok(Launched { child })
}

/// Whether `exec` would run `program`: an executable file at `path` when the name holds a slash,
/// else in a directory of `PATH`. Blocking: it looks at the file system.
fn is_runnable(path: &Path, has_slash: bool) -> bool {
    let executable = |path: &Path| {
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    if has_slash {
        return executable(path);
    }
    let Some(name) = path.file_name() else {
        return false;
    };
    std::env::var_os("PATH")
        .is_some_and(|dirs| std::env::split_paths(&dirs).any(|dir| executable(&dir.join(name))))
}

/// Why a program isn't in a scope.
#[derive(Debug, thiserror::Error)]
enum ScopeError {
    #[error("asking the user manager")]
    Bus(#[source] zbus::Error),
    #[error("the user manager didn't answer in time")]
    NoAnswer,
    #[error("the scope's start job didn't end in time")]
    JobTimeout,
    #[error("the scope's start job ended with {0}")]
    JobResult(String),
    #[error("the user manager's job reports stopped")]
    Reports,
}

impl From<zbus::Error> for ScopeError {
    fn from(error: zbus::Error) -> Self {
        Self::Bus(error)
    }
}

/// Moves `pid` into the transient scope `app-atria-<label>-<pid>.scope` of the user manager
/// (the naming systemd's desktop environment guide gives), the way XDG launchers do, and
/// returns once the scope's start job is done: the pid is in it, or the job failed.
///
/// Connecting and the manager's answer are bounded by `timeouts.manager`; the job's end, which
/// follows once the manager has answered, by `timeouts.job`.
async fn move_to_scope(
    bus: &OnceCell<Connection>,
    timeouts: Timeouts,
    label: &str,
    pid: u32,
) -> Result<(), ScopeError> {
    let (mut finished, job) =
        tokio::time::timeout(timeouts.manager, request_scope(bus, timeouts, label, pid))
            .await
            .map_err(|_elapsed| ScopeError::NoAnswer)??;
    let result = tokio::time::timeout(timeouts.job, async {
        while let Some(signal) =
            std::future::poll_fn(|context| Pin::new(&mut finished).poll_next(context)).await
        {
            if let Ok(args) = signal.args()
                && args.job == job
            {
                return Some(args.result.clone());
            }
        }
        None
    })
    .await
    .map_err(|_elapsed| ScopeError::JobTimeout)?;
    match result.as_deref() {
        Some("done") => Ok(()),
        Some(other) => Err(ScopeError::JobResult(other.to_owned())),
        None => Err(ScopeError::Reports),
    }
}

/// Asks the manager for the scope; the job that starts it, and the stream its end comes on.
async fn request_scope(
    bus: &OnceCell<Connection>,
    timeouts: Timeouts,
    label: &str,
    pid: u32,
) -> Result<(JobRemovedStream, OwnedObjectPath), zbus::Error> {
    let connection = bus
        .get_or_try_init(|| {
            zbus::connection::Builder::session()
                .method_timeout(timeouts.manager)
                .build()
        })
        .await?;
    let description = format!("{label} launched by atria");
    let properties: Vec<(String, OwnedVariant)> = [
        ("Description", Variant::from(description.as_str())),
        ("PIDs", Variant::from(vec![pid])),
        ("CollectMode", Variant::from("inactive-or-failed")),
        ("OOMPolicy", Variant::from("continue")),
    ]
    .into_iter()
    .map(|(key, value)| Ok((key.to_owned(), OwnedVariant::try_from(value)?)))
    .collect::<zbus::Result<_>>()?;
    let manager = ManagerProxy::builder(connection)
        .cache_properties(CacheProperties::No)
        .build()
        .await?;
    // before the call, so the job's end can't come before the launcher listens for it
    let finished = manager.receive_job_removed().await?;
    let job = manager
        .start_transient_unit(
            scope_name(label, pid),
            "fail".to_owned(),
            properties,
            Vec::new(),
        )
        .await?;
    Ok((finished, job))
}

/// `app-atria-<escaped label>-<pid>.scope`; systemd's escaping turns every character but
/// letters, digits and `:_.` into `\xNN` (a leading `.` too). A label that would make the name
/// too long is cut.
fn scope_name(label: &str, pid: u32) -> String {
    let mut escaped = String::new();
    for (index, character) in label.chars().enumerate() {
        let plain = character.is_ascii_alphanumeric()
            || matches!(character, ':' | '_')
            || (character == '.' && index > 0);
        let mut piece = String::new();
        if plain {
            piece.push(character);
        } else {
            let mut bytes = [0; 4];
            for byte in character.encode_utf8(&mut bytes).bytes() {
                piece.push_str("\\x");
                piece.extend(char::from_digit(u32::from(byte >> 4), 16));
                piece.extend(char::from_digit(u32::from(byte & 0xf), 16));
            }
        }
        if escaped.len() + piece.len() > NAME_BYTES {
            break;
        }
        escaped.push_str(&piece);
    }
    format!("app-atria-{escaped}-{pid}.scope")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_is_named_after_its_label_in_systemd_escaping() {
        let name = |label: &str| scope_name(label, 7);
        assert_eq!(name("firefox"), "app-atria-firefox-7.scope");
        assert_eq!(name("my app-x"), "app-atria-my\\x20app\\x2dx-7.scope");
        assert_eq!(name(".hidden"), "app-atria-\\x2ehidden-7.scope");
        assert_eq!(
            name("org.keepassxc.KeePassXC"),
            "app-atria-org.keepassxc.KeePassXC-7.scope"
        );
        assert_eq!(name(&"a".repeat(300)).len(), 10 + NAME_BYTES + 8);
        assert!(name(&"é".repeat(300)).len() <= 256);
    }

    #[tokio::test]
    async fn a_program_starts_in_the_directory_it_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let launched = Launcher::without_scopes()
            .launch_application("test", Some(dir.path()), "sh", ["-c", "pwd > where"])
            .await
            .unwrap();
        launched.wait().await.unwrap();
        let wrote = std::fs::read_to_string(dir.path().join("where")).unwrap();
        assert_eq!(
            Path::new(wrote.trim()).canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
    }

    #[tokio::test]
    async fn a_program_gets_the_activation_token_it_is_launched_with() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("token");
        let line = format!(
            "echo \"$XDG_ACTIVATION_TOKEN $DESKTOP_STARTUP_ID\" > {}",
            out.display()
        );
        let launched = Launcher::without_scopes()
            .with_activation_token(Some("tok-1".into()))
            .launch("sh", ["-c", &line])
            .await
            .unwrap();
        launched.wait().await.unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "tok-1 tok-1\n");
    }

    #[tokio::test]
    async fn a_launch_without_a_token_hands_on_none_of_the_callers() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("token");
        let line = format!(
            "echo \"[$XDG_ACTIVATION_TOKEN][$DESKTOP_STARTUP_ID]\" > {}",
            out.display()
        );
        let mut command = tokio::process::Command::new("sh");
        command.args(["-c", &line]);
        for variable in STARTUP_VARIABLES {
            command.env(variable, "the caller's own");
        }
        let launched = spawn(command, None, None).await.unwrap();
        launched.wait().await.unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "[][]\n");
    }

    #[tokio::test]
    async fn the_shell_units_variables_are_not_handed_on() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("env");
        let mut command = tokio::process::Command::new("sh");
        command
            .args(["-c", r#"env > "$0""#])
            .arg(&out)
            .env("KEPT", "1");
        for variable in UNIT_VARIABLES {
            command.env(variable, "inherited");
        }
        clear_unit_environment(&mut command);
        assert!(command.status().await.unwrap().success());

        let printed = std::fs::read_to_string(&out).unwrap();
        for variable in UNIT_VARIABLES {
            assert!(
                !printed
                    .lines()
                    .any(|line| line.starts_with(&format!("{variable}="))),
                "{variable} was handed on"
            );
        }
        assert!(printed.lines().any(|line| line == "KEPT=1"));
    }

    #[tokio::test]
    async fn a_program_that_isnt_there_is_an_error() {
        let launcher = Launcher::without_scopes();
        assert!(
            launcher
                .launch("/nonexistent/program", [] as [&str; 0])
                .await
                .is_err()
        );
    }

    /// What the fake manager was asked to start.
    #[derive(Debug, Clone, PartialEq)]
    struct Start {
        name: String,
        description: String,
        pids: Vec<u32>,
        collect_mode: String,
        oom_policy: String,
    }

    /// The user manager a test runs against.
    enum Manager {
        Absent,
        /// A start job ends at once.
        Prompt,
        /// A start job ends once this is notified.
        Holding(Arc<tokio::sync::Notify>),
        /// Every transient unit is refused.
        Refusing,
        /// A start job is accepted at once and ends with this result, after the delay.
        Ending(&'static str, Duration),
    }

    /// systemd's manager, as far as the launcher goes, its start jobs as `jobs` says.
    struct FakeManager {
        starts: tokio::sync::mpsc::UnboundedSender<Start>,
        jobs: Manager,
    }

    #[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
    impl FakeManager {
        fn start_transient_unit(
            &self,
            #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
            name: String,
            mode: String,
            properties: Vec<(String, OwnedVariant)>,
            aux: Vec<(String, Vec<(String, OwnedVariant)>)>,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            drop((mode, aux));
            if matches!(self.jobs, Manager::Refusing) {
                return Err(zbus::fdo::Error::AccessDenied("refused".to_owned()));
            }
            Ok(self.start(emitter.into_owned(), name, properties))
        }

        #[zbus(signal)]
        async fn job_removed(
            emitter: &zbus::object_server::SignalEmitter<'_>,
            id: u32,
            job: zbus::ObjectPath<'_>,
            unit: &str,
            result: &str,
        ) -> zbus::Result<()>;
    }

    impl FakeManager {
        /// Records a start and ends its job as `jobs` says.
        fn start(
            &self,
            emitter: zbus::object_server::SignalEmitter<'static>,
            name: String,
            properties: Vec<(String, OwnedVariant)>,
        ) -> OwnedObjectPath {
            let mut properties: std::collections::HashMap<_, _> = properties.into_iter().collect();
            let mut property = |key: &str| properties.remove(key).unwrap();
            self.starts
                .send(Start {
                    name: name.clone(),
                    description: String::try_from(property("Description")).unwrap(),
                    pids: Vec::<u32>::try_from(property("PIDs")).unwrap(),
                    collect_mode: String::try_from(property("CollectMode")).unwrap(),
                    oom_policy: String::try_from(property("OOMPolicy")).unwrap(),
                })
                .unwrap();
            let job = OwnedObjectPath::try_from("/org/freedesktop/systemd1/job/1").unwrap();
            let release = match &self.jobs {
                Manager::Holding(release) => Some(Arc::clone(release)),
                _ => None,
            };
            let (result, delay) = match &self.jobs {
                Manager::Ending(result, delay) => (*result, *delay),
                _ => ("done", Duration::ZERO),
            };
            let removed = job.clone();
            tokio::spawn(async move {
                if let Some(release) = release {
                    release.notified().await;
                }
                tokio::time::sleep(delay).await;
                Self::job_removed(&emitter, 1, removed.as_ref(), &name, result)
                    .await
                    .unwrap();
            });
            job
        }
    }

    struct Systemd {
        _bus: atria_test_support::PrivateBus,
        _manager: Option<Connection>,
        launcher: Launcher,
        starts: tokio::sync::mpsc::UnboundedReceiver<Start>,
    }

    /// A launcher on a private bus with `manager` as the user manager.
    async fn systemd(manager: Manager) -> Systemd {
        systemd_waiting(
            manager,
            Timeouts {
                manager: MANAGER_TIMEOUT,
                job: JOB_TIMEOUT,
            },
        )
        .await
    }

    /// [`systemd`] with a launcher that waits for as long as `timeouts` says.
    async fn systemd_waiting(manager: Manager, timeouts: Timeouts) -> Systemd {
        let bus = atria_test_support::PrivateBus::start();
        let (sender, starts) = tokio::sync::mpsc::unbounded_channel();
        let manager = match manager {
            Manager::Absent => None,
            jobs => Some(
                zbus::connection::Builder::address(bus.address.as_str())
                    .name("org.freedesktop.systemd1")
                    .serve_at(
                        "/org/freedesktop/systemd1",
                        FakeManager {
                            starts: sender,
                            jobs,
                        },
                    )
                    .build()
                    .await
                    .unwrap(),
            ),
        };
        let client = zbus::connection::Builder::address(bus.address.as_str())
            .method_timeout(MANAGER_TIMEOUT)
            .build()
            .await
            .unwrap();
        let launcher = Launcher {
            scopes: Scopes::UserManager {
                bus: Arc::new(OnceCell::new_with(Some(client))),
                timeouts,
            },
            activation_token: None,
        };
        Systemd {
            _bus: bus,
            _manager: manager,
            launcher,
            starts,
        }
    }

    impl Systemd {
        async fn next_start(&mut self) -> Start {
            tokio::time::timeout(Duration::from_secs(10), self.starts.recv())
                .await
                .expect("nothing was started")
                .unwrap()
        }
    }

    #[tokio::test]
    async fn a_launched_program_lives_in_a_scope_of_its_own() {
        let mut systemd = systemd(Manager::Prompt).await;

        let launched = systemd.launcher.launch("sleep", ["5"]).await.unwrap();
        let pid = launched.id().unwrap();

        assert_eq!(
            systemd.next_start().await,
            Start {
                name: format!("app-atria-sleep-{pid}.scope"),
                description: "sleep launched by atria".into(),
                pids: vec![pid],
                collect_mode: "inactive-or-failed".into(),
                oom_policy: "continue".into(),
            }
        );
        drop(launched);
    }

    #[tokio::test]
    async fn an_application_names_its_scope_and_its_description() {
        let mut systemd = systemd(Manager::Prompt).await;

        let launched = systemd
            .launcher
            .launch_application("org.keepassxc.KeePassXC", None, "sleep", ["5"])
            .await
            .unwrap();
        let pid = launched.id().unwrap();
        let start = systemd.next_start().await;
        assert_eq!(
            start.name,
            format!("app-atria-org.keepassxc.KeePassXC-{pid}.scope")
        );
        assert_eq!(
            start.description,
            "org.keepassxc.KeePassXC launched by atria"
        );
        drop(launched);

        let launched = systemd
            .launcher
            .launch_application("firefox-esr", None, "sleep", ["5"])
            .await
            .unwrap();
        let pid = launched.id().unwrap();
        assert_eq!(
            systemd.next_start().await.name,
            format!("app-atria-firefox\\x2desr-{pid}.scope")
        );
        drop(launched);
    }

    #[tokio::test]
    async fn the_arguments_stay_out_of_the_scopes_description() {
        let mut systemd = systemd(Manager::Prompt).await;

        let launched = systemd
            .launcher
            .launch("true", ["a secret the user typed"])
            .await
            .unwrap();
        assert_eq!(
            systemd.next_start().await.description,
            "true launched by atria"
        );
        drop(launched);
    }

    #[tokio::test]
    async fn a_program_stays_held_until_the_job_has_ended_however_long_the_call_took_to_answer() {
        let timeouts = Timeouts {
            manager: Duration::from_millis(300),
            job: Duration::from_secs(10),
        };
        let mut systemd = systemd_waiting(
            Manager::Ending("done", Duration::from_millis(900)),
            timeouts,
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");

        let held = systemd.launcher.clone();
        let argument = marker.clone();
        let starting = tokio::spawn(async move { held.launch("touch", [argument]).await });
        systemd.next_start().await;
        tokio::time::sleep(timeouts.manager * 2).await;
        assert!(
            !marker.exists(),
            "the program ran before the scope's job ended"
        );

        let launched = starting.await.unwrap().unwrap();
        assert!(launched.wait().await.unwrap().success());
        assert!(marker.exists());
    }

    #[tokio::test]
    async fn a_job_that_doesnt_end_releases_the_program_after_the_safety_limit() {
        let systemd = systemd_waiting(
            Manager::Ending("done", Duration::from_secs(60)),
            Timeouts {
                manager: MANAGER_TIMEOUT,
                job: Duration::from_millis(300),
            },
        )
        .await;
        let Scopes::UserManager { bus, timeouts } = &systemd.launcher.scopes else {
            panic!("the test's launcher has no user manager");
        };
        let error = move_to_scope(bus, *timeouts, "true", 1).await.unwrap_err();
        assert!(matches!(error, ScopeError::JobTimeout), "{error:?}");
    }

    #[tokio::test]
    async fn only_a_job_that_is_done_puts_the_program_in_its_scope() {
        for result in ["failed", "canceled", "timeout", "dependency", "skipped"] {
            let systemd = systemd(Manager::Ending(result, Duration::ZERO)).await;
            let Scopes::UserManager { bus, timeouts } = &systemd.launcher.scopes else {
                panic!("the test's launcher has no user manager");
            };
            let error = move_to_scope(bus, *timeouts, "true", 1).await.unwrap_err();
            assert!(
                matches!(&error, ScopeError::JobResult(got) if got == result),
                "{result}: {error:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_program_runs_only_once_it_is_in_its_scope() {
        let release = Arc::new(tokio::sync::Notify::new());
        let mut systemd = systemd(Manager::Holding(Arc::clone(&release))).await;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");

        let held = systemd.launcher.clone();
        let argument = marker.clone();
        let starting = tokio::spawn(async move { held.launch("touch", [argument]).await });
        systemd.next_start().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !marker.exists(),
            "the program ran before it was in its scope"
        );

        release.notify_one();
        let launched = starting.await.unwrap().unwrap();
        assert!(launched.wait().await.unwrap().success());
        assert!(marker.exists());
    }

    #[tokio::test]
    async fn without_a_user_manager_the_program_runs_at_once() {
        let systemd = systemd(Manager::Absent).await;
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ran");

        let launched = tokio::time::timeout(
            Duration::from_secs(1),
            systemd.launcher.launch("touch", [&marker]),
        )
        .await
        .expect("the launch waited")
        .unwrap();
        assert!(launched.wait().await.unwrap().success());
        assert!(marker.exists());
    }

    #[tokio::test]
    async fn only_a_user_manager_that_is_there_and_refuses_is_worth_a_warning() {
        for (manager, warns) in [(Manager::Absent, false), (Manager::Refusing, true)] {
            let systemd = systemd(manager).await;
            let Scopes::UserManager { bus, timeouts } = &systemd.launcher.scopes else {
                panic!("the test's launcher has no user manager");
            };
            let error = move_to_scope(bus, *timeouts, "true", 1).await.unwrap_err();
            let ScopeError::Bus(error) = error else {
                panic!("not an error of the bus: {error:?}");
            };
            assert_eq!(!no_user_manager(&error), warns, "{error:?}");
        }
    }

    #[tokio::test]
    async fn a_held_program_starts_in_the_directory_it_is_given_with_its_arguments() {
        let systemd = systemd(Manager::Prompt).await;
        let dir = tempfile::tempdir().unwrap();

        let launched = systemd
            .launcher
            .launch_application(
                "test",
                Some(dir.path()),
                "sh",
                ["-c", r#"pwd > "$1""#, "sh", "where it ran"],
            )
            .await
            .unwrap();
        assert!(launched.wait().await.unwrap().success());
        let wrote = std::fs::read_to_string(dir.path().join("where it ran")).unwrap();
        assert_eq!(
            Path::new(wrote.trim()).canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
    }

    #[tokio::test]
    async fn a_program_that_isnt_there_is_an_error_before_anything_starts() {
        let mut systemd = systemd(Manager::Prompt).await;

        for program in ["/nonexistent/program", "no-such-program-on-the-path"] {
            let launched = systemd.launcher.launch(program, [] as [&str; 0]).await;
            assert_eq!(
                launched.unwrap_err().kind(),
                io::ErrorKind::NotFound,
                "{program}"
            );
        }
        assert!(systemd.starts.try_recv().is_err());
    }

    /// Uses the user's own systemd: it makes a scope that ends with its last process, a few
    /// seconds later.
    #[tokio::test]
    #[ignore = "manual: creates a scope in the user's systemd"]
    async fn under_the_users_systemd_what_a_program_leaves_behind_is_in_its_scope() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");

        let asked = std::time::Instant::now();
        let launched = Launcher::user()
            .launch(
                "sh",
                [
                    OsStr::new("-c"),
                    OsStr::new(r#"sleep 3 & echo $! > "$1""#),
                    OsStr::new("sh"),
                    pid_file.as_os_str(),
                ],
            )
            .await
            .unwrap();
        let took = asked.elapsed();
        let scope = format!("app-atria-sh-{}.scope", launched.id().unwrap());
        assert!(launched.wait().await.unwrap().success());

        let left = std::fs::read_to_string(&pid_file).unwrap();
        let cgroup = std::fs::read_to_string(format!("/proc/{}/cgroup", left.trim())).unwrap();
        assert!(cgroup.trim_end().ends_with(&scope), "{cgroup}");
        assert!(took < JOB_TIMEOUT, "the launch took {took:?}");
        eprintln!("the launch took {took:?}");
    }
}
