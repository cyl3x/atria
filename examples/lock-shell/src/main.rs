//! The shell for walking a config against the headless session's fakes: the lock asks a PAM stack
//! of its own that accepts a fixed password (`open-sesame`), and the polkit agent runs a fake
//! helper that accepts the same one. It refuses to run anywhere but in the headless session: it
//! locks the session it runs in, anyone who reads this file knows the password, and the helper is
//! where a typed password goes. Neither lives in the `atria` binary, which has no variable or
//! flag for either.
//!
//! The stacks are files in a directory of the session, read by the `atria-lock-auth-confdir`
//! helper beside this program (`cargo build -p atria-lock-pam --features test-confdir`), never
//! `/etc/pam.d`. The methods are the config's `[atria.lock.methods.*]`; a passive method accepts while
//! the file `accept-SERVICE` exists in the session's runtime directory.
//!
//! ```text
//! headless start --outputs 2
//! headless fakes
//! headless lock-shell ~/.config/atria
//! headless-fakes logind lock
//! ```

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use atria::Shell;
use atria_core::error_chain;
use atria_lock::{Backends as LockBackends, Lock, LockConfig, MethodSpec};
use atria_polkit::{Backends, Helper, Polkit, PolkitConfig};
use lock_shell::{PASSWORD, this_session};

/// The fake helper's program, beside this one.
const HELPER: &str = "headless-polkit-helper";

/// The PAM helper that reads its stacks from a directory, beside this one.
const LOCK_AUTH: &str = "atria-lock-auth-confdir";

fn main() -> ExitCode {
    let started = Instant::now();
    atria::logging::init();
    let session = match this_session() {
        Ok(session) => session,
        Err(problem) => {
            tracing::error!(
                "lock-shell locks the session it runs in with a password that's in its source: run it in the headless session only (docs/testing.md): {problem}"
            );
            return ExitCode::FAILURE;
        }
    };
    let helper = match polkit_helper(&session) {
        Ok(helper) => helper,
        Err(problem) => {
            tracing::error!("lock-shell has no polkit helper: {problem}");
            return ExitCode::FAILURE;
        }
    };
    let dir = std::env::args_os().nth(1).map(PathBuf::from);
    let methods = methods(dir.as_deref());
    let (auth, confdir) = match lock_stacks(&session, &methods) {
        Ok(made) => made,
        Err(problem) => {
            tracing::error!("lock-shell has no PAM stacks for the lock: {problem}");
            return ExitCode::FAILURE;
        }
    };
    let builder = Shell::builder();
    let lock = LockConfig::new(
        LockBackends {
            system_bus: Some(format!("unix:path={}/system-bus", session.display())),
            marker: atria_core::runtime_dir::display_dir_from_env().map(|dir| dir.join("locked")),
            started,
        },
        auth,
        methods,
        builder.ui(),
    )
    .with_service_dirs(vec![confdir]);
    let polkit = PolkitConfig::new(
        Backends {
            helper: Helper::Program(helper),
            ..Backends::system()
        },
        builder.ui(),
    );
    let mut builder = builder.replace::<Lock>(lock).replace::<Polkit>(polkit);
    if let Some(dir) = dir {
        builder = builder.config_dir(dir);
    }
    match builder.build().and_then(Shell::run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = error_chain(&error), "lock-shell stopped");
            ExitCode::FAILURE
        }
    }
}

/// The `[atria.lock.methods.*]` of the config's `settings.toml`: the password alone without any.
fn methods(dir: Option<&Path>) -> Vec<MethodSpec> {
    let table = dir
        .and_then(|dir| atria_framework::Settings::load(&dir.join("settings.toml")).ok())
        .and_then(|settings| settings.runtime("lock").cloned());
    atria_lock::methods::from_settings(table.as_ref()).unwrap_or_else(|reason| {
        tracing::error!(
            reason,
            "the `atria.lock` table isn't valid: the password method only"
        );
        vec![MethodSpec::password()]
    })
}

/// A script in the session's runtime directory that runs the fake helper on the session's system
/// bus: the agent starts its helper with a cleared environment, so the bus can't reach it by one.
fn polkit_helper(session: &Path) -> Result<PathBuf, String> {
    let exe = beside_this_program(HELPER)?;
    let script = format!(
        "#!/bin/sh\nexec {} {} \"$@\"\n",
        quoted(&exe)?,
        quoted(&session.join("system-bus"))?
    );
    executable(&session.join("runtime/polkit-helper"), &script)
}

/// The PAM helper's wrapper that gives it the stacks' directory, and that directory: one stack for
/// each method's service, the typed one checking the fixed password and a passive one asking
/// whether `accept-SERVICE` exists.
fn lock_stacks(session: &Path, methods: &[MethodSpec]) -> Result<(PathBuf, PathBuf), String> {
    let runtime = session.join("runtime");
    let confdir = runtime.join("lock-pam");
    std::fs::create_dir_all(&confdir)
        .map_err(|error| format!("making {}: {error}", confdir.display()))?;
    let modules = pam_modules()?;
    let tr = which("tr")?;
    let typed = executable(
        &confdir.join("check-password"),
        &format!(
            "#!/bin/sh\np=$({tr} -d '\\000\\n')\n[ \"$p\" = '{PASSWORD}' ]\n",
            tr = quoted(&tr)?
        ),
    )?;
    for method in methods {
        let (program, flags) = if method.passive {
            let accept = runtime.join(format!("accept-{}", method.service));
            let program = executable(
                &confdir.join(format!("check-{}", method.service)),
                &format!("#!/bin/sh\n[ -e {} ]\n", quoted(&accept)?),
            )?;
            (program, "quiet")
        } else {
            (typed.clone(), "expose_authtok quiet")
        };
        // pam_exec's failure is a system error: ignore it so that pam_deny refuses
        let stack = format!(
            "auth [success=1 default=ignore] {modules}/pam_exec.so {flags} {}\nauth requisite {modules}/pam_deny.so\nauth required {modules}/pam_permit.so\n",
            program.display()
        );
        std::fs::write(confdir.join(&method.service), stack)
            .map_err(|error| format!("writing the stack of {}: {error}", method.service))?;
    }
    let exe = beside_this_program(LOCK_AUTH)?;
    let wrapper = executable(
        &runtime.join("lock-auth"),
        &format!(
            "#!/bin/sh\nATRIA_TEST_PAM_CONFDIR={} exec {} \"$@\"\n",
            quoted(&confdir)?,
            quoted(&exe)?
        ),
    )?;
    Ok((wrapper, confdir))
}

/// Linux-PAM's modules: `$ATRIA_TEST_PAM_MODULES`, else the store path the dev shell's pkg-config
/// points at.
fn pam_modules() -> Result<String, String> {
    if let Ok(dir) = std::env::var("ATRIA_TEST_PAM_MODULES") {
        return Ok(dir);
    }
    std::env::var("PKG_CONFIG_PATH")
        .unwrap_or_default()
        .split(':')
        .find(|path| path.contains("linux-pam"))
        .map(|path| format!("{}/security", path.trim_end_matches("/pkgconfig")))
        .ok_or_else(|| "no linux-pam in PKG_CONFIG_PATH (or ATRIA_TEST_PAM_MODULES)".to_owned())
}

fn which(name: &str) -> Result<PathBuf, String> {
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| format!("no {name} on PATH"))
}

fn beside_this_program(name: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("finding this program: {error}"))?
        .with_file_name(name);
    if exe.is_file() {
        Ok(exe)
    } else {
        Err(format!("{} is not beside this program", exe.display()))
    }
}

fn quoted(path: &Path) -> Result<String, String> {
    let text = path.to_string_lossy();
    if text.contains('\'') {
        Err(format!("{text} has a quote in it"))
    } else {
        Ok(format!("'{text}'"))
    }
}

fn executable(path: &Path, script: &str) -> Result<PathBuf, String> {
    std::fs::write(path, script).map_err(|error| format!("writing {}: {error}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("making {} executable: {error}", path.display()))?;
    Ok(path.to_owned())
}
