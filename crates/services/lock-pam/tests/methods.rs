//! The lock's authentication methods against real PAM: Linux-PAM's own modules from the store
//! (`pam_faillock`, `pam_exec`, `pam_deny`, `pam_permit`, and two compiled from `tests/fixtures/`:
//! a fake second factor, `otp.c`, and a recorder of `pam_setcred`, `setcred.c`), read from a
//! temporary directory by the `test-confdir` helper. Never `/etc/pam.d`, and never the user's PAM:
//! the helper has no stack without `$ATRIA_TEST_PAM_CONFDIR`. The compositor is a `FakePlatform`.
#![cfg(test)]

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use atria_core::actor::Demand;
use atria_lock::{
    Answer, Backends, Lock, LockAction, LockConfig, LockFailure, LockPhase, LockState, LockView,
    MethodSpec, MethodState, Timing,
};
use atria_test_support::{FakePlatform, Running, until};
use tempfile::TempDir;
use tokio::task::LocalSet;

const PATIENCE: Duration = Duration::from_secs(30);

fn tool(name: &str) -> String {
    for dir in std::env::var("PATH").unwrap_or_default().split(':') {
        let path = Path::new(dir).join(name);
        if path.is_file() {
            return path.display().to_string();
        }
    }
    panic!("no {name} on PATH");
}

/// Linux-PAM's modules: `$ATRIA_TEST_PAM_MODULES`, else the store path the dev shell's pkg-config
/// points at, else the first directory of the distributions that holds `pam_unix.so`.
fn modules() -> String {
    if let Ok(dir) = std::env::var("ATRIA_TEST_PAM_MODULES") {
        return dir;
    }
    let store = std::env::var("PKG_CONFIG_PATH").ok().and_then(|paths| {
        paths
            .split(':')
            .find(|path| path.contains("linux-pam"))
            .map(|path| format!("{}/security", path.trim_end_matches("/pkgconfig")))
    });
    store
        .or_else(|| {
            [
                "/usr/lib/security",
                "/usr/lib64/security",
                "/usr/lib/x86_64-linux-gnu/security",
                "/lib/security",
            ]
            .into_iter()
            .find(|dir| Path::new(dir).join("pam_unix.so").is_file())
            .map(str::to_owned)
        })
        .expect("no PAM modules found: set ATRIA_TEST_PAM_MODULES to the directory of pam_unix.so")
}

/// Writes an executable file through a process of its own. A file this process holds open for
/// writing is held by every child forked meanwhile until it execs, and an exec of the file in that
/// time fails with "Text file busy": the service starts helpers from other threads.
fn executable(file: &Path, text: &str) {
    let mut writer = Command::new("sh")
        .args(["-c", r#"cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(file)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    writer
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
    assert!(writer.wait().unwrap().success());
}

struct Env {
    dir: TempDir,
    modules: String,
}

impl Env {
    fn new() -> Self {
        let env = Self {
            dir: TempDir::new().unwrap(),
            modules: modules(),
        };
        fs::create_dir_all(env.path("conf")).unwrap();
        // the wrapper: its pid is the helper's (exec); it logs one line per start
        let helper = env.path("helper");
        executable(
            &helper,
            &format!(
                "#!/bin/sh\nfor a; do last=$a; done\necho $$ >> {d}/start.$last\n\
                 ATRIA_TEST_PAM_CONFDIR={d}/conf exec {bin} \"$@\"\n",
                d = env.dir.path().display(),
                bin = env!("CARGO_BIN_EXE_atria-lock-auth-confdir"),
            ),
        );
        env
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn script(&self, name: &str, body: &str) -> String {
        let file = self.path(name);
        executable(
            &file,
            &format!("#!/bin/sh\nD={}\n{body}\n", self.dir.path().display()),
        );
        file.display().to_string()
    }

    fn stack(&self, service: &str, text: &str) {
        fs::write(self.path("conf").join(service), text).unwrap();
    }

    /// `pam_exec`'s non-zero exit is a system error, not a refusal: `ignore` it and let `pam_deny`
    /// refuse. `with_faillock` is the shared tally's stack.
    fn exec_stack(&self, program: &str, flags: &str, with_faillock: bool) -> String {
        let (m, d) = (&self.modules, self.dir.path().display());
        if with_faillock {
            format!(
                "auth required {m}/pam_faillock.so preauth deny=3 unlock_time=600 dir={d}\n\
                 auth [success=1 default=ignore] {m}/pam_exec.so {flags} quiet {program}\n\
                 auth [default=die] {m}/pam_faillock.so authfail deny=3 unlock_time=600 dir={d}\n\
                 auth required {m}/pam_faillock.so authsucc deny=3 unlock_time=600 dir={d}\n\
                 auth required {m}/pam_permit.so\n"
            )
        } else {
            format!(
                "auth [success=1 default=ignore] {m}/pam_exec.so {flags} quiet {program}\n\
                 auth requisite {m}/pam_deny.so\n\
                 auth required {m}/pam_permit.so\n"
            )
        }
    }

    /// A program that accepts the password `right` on its standard input.
    fn check(&self) -> String {
        let tr = tool("tr");
        self.script(
            "check.sh",
            &format!("p=$({tr} -d '\\000\\n')\n[ \"$p\" = right ]"),
        )
    }

    fn password_stack(&self, with_faillock: bool) {
        self.stack(
            "password",
            &self.exec_stack(&self.check(), "expose_authtok", with_faillock),
        );
    }

    /// The password stack with the module of `tests/fixtures/setcred.c` last; `extra` is its
    /// second argument. Returns the file it records the flags of `pam_setcred` to.
    fn setcred_stack(&self, extra: &str) -> PathBuf {
        let module = self.path("setcred.so");
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/setcred.c");
        assert!(
            Command::new("cc")
                .args(["-shared", "-fPIC", "-o"])
                .arg(&module)
                .arg(&source)
                .status()
                .unwrap()
                .success()
        );
        let record = self.path("setcred.log");
        let stack = self.exec_stack(&self.check(), "expose_authtok", false);
        self.stack(
            "password",
            &format!(
                "{stack}auth required {} {} {extra}\n",
                module.display(),
                record.display()
            ),
        );
        record
    }

    fn starts(&self, id: &str) -> usize {
        fs::read_to_string(self.path(&format!("start.{id}"))).map_or(0, |text| text.lines().count())
    }

    fn pids(&self, id: &str) -> Vec<u32> {
        fs::read_to_string(self.path(&format!("start.{id}")))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }
}

/// A program that outlives its helper (`pam_exec` runs it in a session of its own) is killed when
/// the test ends: each long-running script lists its pid in `sleepers`.
impl Drop for Env {
    fn drop(&mut self) {
        let listed = fs::read_to_string(self.path("sleepers")).unwrap_or_default();
        for pid in listed
            .lines()
            .filter_map(|line| line.trim().parse::<u32>().ok())
        {
            // before its `exec`, the script is the process
            let dir = self.dir.path().display().to_string();
            let is_ours = fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|command| {
                command.starts_with(tool("sleep").as_bytes())
                    || command
                        .windows(dir.len())
                        .any(|part| part == dir.as_bytes())
            });
            if is_ours {
                // a process that ended meanwhile is what this wants
                let _gone = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
            }
        }
    }
}

fn spec(id: &str, passive: bool) -> MethodSpec {
    MethodSpec {
        id: id.to_owned(),
        label: id.to_owned(),
        passive,
        service: id.to_owned(),
    }
}

struct Fx {
    running: Running<Lock>,
    platform: FakePlatform,
}

impl std::ops::Deref for Fx {
    type Target = Running<Lock>;

    fn deref(&self) -> &Self::Target {
        &self.running
    }
}

impl std::ops::DerefMut for Fx {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.running
    }
}

/// A locked session with the methods `specs`, and a window that reads them.
async fn locked(env: &Env, specs: Vec<MethodSpec>, deadline: u64, backoff: u64) -> Fx {
    let timing = Timing {
        deadline: Duration::from_secs(deadline),
        backoff: Duration::from_millis(backoff),
        ..Timing::default()
    };
    locked_with(env, specs, timing).await
}

async fn locked_with(env: &Env, specs: Vec<MethodSpec>, timing: Timing) -> Fx {
    let platform = FakePlatform::new();
    let config = LockConfig::new(
        Backends {
            system_bus: None,
            marker: None,
            started: Instant::now(),
        },
        env.path("helper"),
        specs,
        platform.ui(),
    )
    .with_timing(timing)
    .with_service_dirs(vec![env.path("conf")]);
    let mut fx = Fx {
        running: Running::start(config),
        platform,
    };
    fx.running.until_available().await;
    fx.mailbox.demand(Demand::default().read(LockView::METHODS));
    fx.mailbox.act(LockAction);
    until(&mut fx.running.snapshot, |state| {
        state.phase == LockPhase::Locked
    })
    .await;
    fx
}

fn answer(fx: &Fx, text: &str) {
    fx.mailbox.act(Answer { text: text.into() });
}

async fn within(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < end, "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn gone(pid: u32) -> bool {
    !Path::new(&format!("/proc/{pid}")).exists()
        || fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| stat.contains(") Z "))
}

fn method(state: &LockState, id: &str) -> MethodState {
    state
        .methods
        .iter()
        .find(|method| method.id == id)
        .unwrap()
        .state
}

macro_rules! local {
    ($(#[$meta:meta])* async fn $name:ident() $body:block) => {
        $(#[$meta])*
        #[tokio::test]
        async fn $name() {
            LocalSet::new().run_until(async $body).await;
        }
    };
}

local! {
    /// A passive success unlocks while the typed method never started.
    async fn a_passive_success_unlocks_while_the_password_never_started() {
        let env = Env::new();
        env.password_stack(false);
        let ok = env.script("ok.sh", &format!("{} 1", tool("sleep")));
        env.stack("fingerprint", &env.exec_stack(&ok, "stdout", false));
        let begin = Instant::now();
        let mut fx = locked(
            &env,
            vec![spec("password", false), spec("fingerprint", true)],
            60,
            100,
        )
        .await;
        let state = until(&mut fx.running.snapshot, |state| {
            state.phase == LockPhase::Unlocking
        })
        .await;
        assert!(begin.elapsed() >= Duration::from_millis(900), "{:?}", begin.elapsed());
        assert_eq!(env.starts("password"), 0, "the typed method never started");
        assert_eq!(state.failure, None);
        fx.running.shutdown().await;
    }
}

local! {
    /// A typed password unlocks and ends the passive helper, and with it the program `pam_exec`
    /// started in a session of its own, which a kill of the helper's group never reaches.
    async fn a_typed_password_ends_the_passive_helper_and_what_pam_exec_started() {
        let env = Env::new();
        env.password_stack(false);
        let hold = env.script(
            "hold.sh",
            &format!(
                "echo $$ >> $D/sleepers\necho $$ > $D/child.tmp\n{} $D/child.tmp $D/child.pid\nexec {} 600",
                tool("mv"),
                tool("sleep")
            ),
        );
        env.stack("fingerprint", &env.exec_stack(&hold, "stdout", false));
        let mut fx = locked(
            &env,
            vec![spec("password", false), spec("fingerprint", true)],
            60,
            100,
        )
        .await;
        within("the passive method started", || {
            env.starts("fingerprint") == 1 && env.path("child.pid").exists()
        })
        .await;
        let state = until(&mut fx.running.snapshot, |state| {
            method(state, "fingerprint") == MethodState::Active
        })
        .await;
        assert_eq!(state.prompt.label, "password");
        let helper = env.pids("fingerprint")[0];
        let child: u32 = fs::read_to_string(env.path("child.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();

        answer(&fx, "right");
        until(&mut fx.running.snapshot, |state| {
            state.phase == LockPhase::Unlocking
        })
        .await;
        within("the passive helper is gone", || gone(helper)).await;
        within("what pam_exec started is gone", || gone(child)).await;
        fx.running.shutdown().await;
    }
}

/// Six passive conversations are refused, and then the password is answered.
async fn six_passive_failures() -> LockState {
    let env = Env::new();
    env.password_stack(true);
    let no = env.script("no.sh", "echo 'No match'\nexit 1");
    env.stack("fingerprint", &env.exec_stack(&no, "stdout", false));
    env.stack("face", &env.exec_stack(&no, "stdout", false));
    let mut fx = locked(
        &env,
        vec![
            spec("password", false),
            spec("fingerprint", true),
            spec("face", true),
        ],
        60,
        100,
    )
    .await;
    let end = Instant::now() + PATIENCE;
    loop {
        fx.platform.activity();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let state = fx.running.snapshot.borrow().value.as_ref().clone();
        if method(&state, "fingerprint") == MethodState::Exhausted
            && method(&state, "face") == MethodState::Exhausted
        {
            break;
        }
        assert!(Instant::now() < end, "not exhausted: {state:?}");
    }
    assert_eq!(
        env.starts("fingerprint") + env.starts("face"),
        6,
        "three conversations each"
    );
    answer(&fx, "right");
    let state = until(&mut fx.running.snapshot, |state| {
        state.phase == LockPhase::Unlocking || state.failure.is_some()
    })
    .await;
    state.value.as_ref().clone()
}

local! {
    async fn passive_refusals_never_lock_the_password_out_when_their_stacks_have_no_faillock() {
        let state = six_passive_failures().await;
        assert_eq!(state.phase, LockPhase::Unlocking, "{state:?}");
    }
}

local! {
    async fn a_passive_stack_with_faillock_is_never_started_so_the_password_is_not_locked_out() {
        let env = Env::new();
        env.password_stack(true);
        let no = env.script("no.sh", "echo 'No match'\nexit 1");
        env.stack("fingerprint", &env.exec_stack(&no, "stdout", true));
        let mut fx = locked(
            &env,
            vec![spec("password", false), spec("fingerprint", true)],
            60,
            100,
        )
        .await;
        for _ in 0..4 {
            fx.platform.activity();
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let state = fx.running.snapshot.borrow().value.as_ref().clone();
        assert_eq!(method(&state, "fingerprint"), MethodState::Unavailable);
        assert_eq!(env.starts("fingerprint"), 0, "never started");
        answer(&fx, "right");
        let state = until(&mut fx.running.snapshot, |state| {
            state.phase == LockPhase::Unlocking || state.failure.is_some()
        })
        .await;
        assert_eq!(state.value.phase, LockPhase::Unlocking, "{state:?}");
        fx.running.shutdown().await;
    }
}

/// A passive helper killed from outside backs off before it restarts: a fake fprintd claim (held
/// while the holder lives, freed late) is busy for an eager restart and free after the back-off.
async fn claim_run(backoff_ms: u64) -> (usize, Duration) {
    let env = Env::new();
    env.password_stack(false);
    let claim = env.script(
        "claim.sh",
        &format!(
            "if [ -e $D/claim ]; then echo busy >> $D/busy; echo 'error device busy'; exit 1; fi\n\
             echo $PPID > $D/claim\necho $$ >> $D/sleepers\nexec {} 600",
            tool("sleep")
        ),
    );
    env.stack("fingerprint", &env.exec_stack(&claim, "stdout", false));
    // no gap between two starts, so that only the back-off keeps a restart off the claim
    let timing = Timing {
        gap: Duration::ZERO,
        backoff: Duration::from_millis(backoff_ms),
        ..Timing::default()
    };
    let mut fx = locked_with(
        &env,
        vec![spec("password", false), spec("fingerprint", true)],
        timing,
    )
    .await;
    within("the first start", || {
        env.starts("fingerprint") == 1 && env.path("claim").exists()
    })
    .await;
    let claim_file = env.path("claim");
    let busy_file = env.path("busy");
    let eager = backoff_ms == 0;
    let daemon = tokio::task::spawn_local(async move {
        loop {
            if let Ok(text) = fs::read_to_string(&claim_file)
                && let Ok(pid) = text.trim().parse::<u32>()
                && gone(pid)
            {
                // an eager restart must meet the claim, however late it comes: the claim is freed
                // once it was busy; with a back-off it is freed soon, well before the restart
                if eager {
                    if busy_file.exists() {
                        let _released = fs::remove_file(&claim_file);
                    }
                } else {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let _released = fs::remove_file(&claim_file);
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let pid = env.pids("fingerprint")[0];
    let killed = Instant::now();
    rustix::process::kill_process_group(
        rustix::process::Pid::from_raw(i32::try_from(pid).unwrap()).unwrap(),
        rustix::process::Signal::KILL,
    )
    .unwrap();
    until(&mut fx.running.snapshot, |state| {
        method(state, "fingerprint") == MethodState::Paused
    })
    .await;
    fx.platform.activity();
    within("the restart", || env.starts("fingerprint") >= 2).await;
    let waited = killed.elapsed();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    daemon.abort();
    let busy = fs::read_to_string(env.path("busy")).map_or(0, |text| text.lines().count());
    (busy, waited)
}

local! {
    async fn a_killed_passive_conversation_backs_off_so_the_claim_is_free() {
        let (busy_without, _) = claim_run(0).await;
        let (busy_with, waited_with) = claim_run(1500).await;
        assert!(busy_without >= 1, "without a back-off the reader is busy");
        assert!(waited_with >= Duration::from_millis(1400), "{waited_with:?}");
        assert_eq!(busy_with, 0);
    }
}

local! {
    /// An idle lock with a typed method has no helper and no deadline: a started conversation is
    /// what arms one.
    async fn a_locked_idle_lock_starts_nothing() {
        let env = Env::new();
        env.password_stack(false);
        let fx = locked(&env, vec![spec("password", false)], 1, 100).await;
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(env.starts("password"), 0);
        fx.running.shutdown().await;
    }
}

local! {
    /// A reload tears the lock windows down and builds new ones: the password needs neither.
    async fn a_reload_while_locked_keeps_the_password() {
        let env = Env::new();
        env.password_stack(false);
        let hold = env.script(
            "hold.sh",
            &format!(
                "echo $$ >> $D/sleepers\necho $$ > $D/child.tmp\n{} $D/child.tmp $D/child.pid\nexec {} 600",
                tool("mv"),
                tool("sleep")
            ),
        );
        env.stack("fingerprint", &env.exec_stack(&hold, "stdout", false));
        let mut fx = locked(
            &env,
            vec![spec("password", false), spec("fingerprint", true)],
            60,
            100,
        )
        .await;
        fx.mailbox.demand(Demand::default());
        // the program `pam_exec` starts is what the helper has to end: answer once it runs
        within("the passive method started", || {
            env.starts("fingerprint") == 1 && env.path("child.pid").exists()
        })
        .await;
        let state = until(&mut fx.running.snapshot, |state| {
            method(state, "fingerprint") == MethodState::Active
        })
        .await;
        assert_eq!(state.phase, LockPhase::Locked);
        answer(&fx, "right");
        until(&mut fx.running.snapshot, |state| {
            state.phase == LockPhase::Unlocking
        })
        .await;
        fx.running.shutdown().await;
    }
}

local! {
    /// A stack that asks the password and then a code is answered through `prompt` and `answer`.
    async fn two_prompts_in_order() {
        let env = Env::new();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/otp.c");
        let module = env.path("otp.so");
        assert!(
            Command::new("cc")
                .args(["-shared", "-fPIC", "-o"])
                .arg(&module)
                .arg(&source)
                .status()
                .unwrap()
                .success()
        );
        let (m, check) = (&env.modules, env.check());
        env.stack(
            "password",
            &format!(
                "auth [success=1 default=ignore] {m}/pam_exec.so expose_authtok quiet {check}\n\
                 auth requisite {m}/pam_deny.so\n\
                 auth required {}\n",
                module.display()
            ),
        );
        let mut fx = locked(&env, vec![spec("password", false)], 60, 100).await;
        answer(&fx, "right");
        let state = until(&mut fx.running.snapshot, |state| state.awaiting).await;
        assert_eq!(state.prompt.label, "Code: ");
        assert!(!state.prompt.echo);
        assert!(!state.checking);
        answer(&fx, "000000");
        let state = until(&mut fx.running.snapshot, |state| state.failure.is_some()).await;
        assert_eq!(state.failure, Some(LockFailure::WrongSecret));
        assert_eq!(state.prompt.label, "password", "the next attempt starts over");

        answer(&fx, "right");
        until(&mut fx.running.snapshot, |state| state.awaiting).await;
        answer(&fx, "123456");
        until(&mut fx.running.snapshot, |state| {
            state.phase == LockPhase::Unlocking
        })
        .await;
        fx.running.shutdown().await;
    }
}

/// `PAM_REFRESH_CRED`
const REFRESH_CRED: &str = "16";

local! {
    /// A success refreshes the credentials once, and a failure leaves them alone.
    async fn an_unlock_refreshes_the_credentials_and_a_refusal_does_not() {
        let env = Env::new();
        let record = env.setcred_stack("");
        let mut fx = locked(&env, vec![spec("password", false)], 60, 100).await;
        answer(&fx, "wrong");
        until(&mut fx.running.snapshot, |state| state.failure.is_some()).await;
        assert!(!record.exists(), "a refusal records nothing");
        answer(&fx, "right");
        until(&mut fx.running.snapshot, |state| {
            state.phase == LockPhase::Unlocking
        })
        .await;
        assert_eq!(fs::read_to_string(&record).unwrap().trim(), REFRESH_CRED);
        fx.running.shutdown().await;
    }
}

local! {
    /// A passive success refreshes too.
    async fn a_passive_success_refreshes_the_credentials() {
        let env = Env::new();
        let record = env.setcred_stack("");
        let ok = env.script("ok.sh", "exit 0");
        let module = env.path("setcred.so");
        let stack = env.exec_stack(&ok, "stdout", false);
        env.stack(
            "fingerprint",
            &format!("{stack}auth required {} {}\n", module.display(), record.display()),
        );
        let methods = vec![spec("password", false), spec("fingerprint", true)];
        let mut fx = locked(&env, methods, 60, 100).await;
        until(&mut fx.running.snapshot, |state| {
            state.phase == LockPhase::Unlocking
        })
        .await;
        assert_eq!(fs::read_to_string(&record).unwrap().trim(), REFRESH_CRED);
        fx.running.shutdown().await;
    }
}

local! {
    /// A refresh that fails is no refusal.
    async fn a_failing_refresh_still_unlocks() {
        let env = Env::new();
        let record = env.setcred_stack("fail");
        let mut fx = locked(&env, vec![spec("password", false)], 60, 100).await;
        answer(&fx, "right");
        let state = until(&mut fx.running.snapshot, |state| {
            state.phase == LockPhase::Unlocking || state.failure.is_some()
        })
        .await;
        assert_eq!(state.value.phase, LockPhase::Unlocking, "{state:?}");
        assert_eq!(fs::read_to_string(&record).unwrap().trim(), REFRESH_CRED);
        fx.running.shutdown().await;
    }
}
