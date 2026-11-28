//! The fake polkit helper of the test shell: it speaks polkit's helper protocol, asks for a
//! password and accepts `open-sesame`. On a match it reports to the session's fake polkitd with
//! `AuthenticationAgentResponse2`, as the real helper does to the real one (which takes it from
//! root only, so this program can't approve anything real), and then says `SUCCESS`.
//!
//! The shell's script runs it as `headless-polkit-helper SYSTEM_BUS_SOCKET USER` with the cookie on
//! standard input. It refuses a bus that isn't a headless session's.

use std::collections::HashMap;
use std::io::Write as _;
use std::process::ExitCode;

use lock_shell::{PASSWORD, TOUCHES};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use zbus::Variant;

/// Says why it stops, on standard error, where the agent logs it.
fn complain(text: &str) {
    // a closed standard error leaves nobody to tell
    writeln!(std::io::stderr(), "{text}").unwrap_or_default();
}

fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let (Some(socket), Some(user), None) = (arguments.next(), arguments.next(), arguments.next())
    else {
        complain(
            "usage: headless-polkit-helper SYSTEM_BUS_SOCKET USER, the cookie on standard input",
        );
        return ExitCode::FAILURE;
    };
    if !socket.contains("/atria-headless/") || !socket.ends_with("/system-bus") {
        complain(&format!(
            "{socket} is not the system bus of a headless session"
        ));
        return ExitCode::FAILURE;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            complain(&format!("starting the runtime: {error}"));
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(authenticate(&socket, &user)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            complain(&problem);
            ExitCode::FAILURE
        }
    }
}

async fn authenticate(socket: &str, user: &str) -> Result<(), String> {
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let mut output = tokio::io::stdout();
    let mut read = async || {
        input
            .next_line()
            .await
            .map_err(|error| format!("reading standard input: {error}"))?
            .ok_or_else(|| "standard input ended".to_owned())
    };
    let cookie = read().await?;
    let mut say = async |text: &str| {
        output
            .write_all(text.as_bytes())
            .await
            .map_err(|error| format!("writing standard output: {error}"))?;
        output
            .flush()
            .await
            .map_err(|error| format!("writing standard output: {error}"))
    };
    say("PAM_PROMPT_ECHO_OFF Password: \n").await?;
    let answer = read().await?;
    if answer == TOUCHES {
        for _ in 0..2 {
            say("PAM_TEXT_INFO Place your finger on the reader\nPAM_ERROR_MSG Failed to match fingerprint\n")
                .await?;
        }
    }
    if answer != PASSWORD {
        say("PAM_ERROR_MSG Authentication failure\nFAILURE\n").await?;
        return Ok(());
    }
    let uid = nix::unistd::User::from_name(user)
        .ok()
        .flatten()
        .map_or_else(|| nix::unistd::getuid().as_raw(), |user| user.uid.as_raw());
    let connection = zbus::connection::Builder::address(format!("unix:path={socket}").as_str())
        .build()
        .await
        .map_err(|error| format!("connecting to {socket}: {error}"))?;
    let identity = ("unix-user", HashMap::from([("uid", Variant::from(uid))]));
    connection
        .call_method(
            Some("org.freedesktop.PolicyKit1"),
            "/org/freedesktop/PolicyKit1/Authority",
            Some("org.freedesktop.PolicyKit1.Authority"),
            "AuthenticationAgentResponse2",
            &(uid, cookie, identity),
        )
        .await
        .map_err(|error| format!("telling polkitd: {error}"))?;
    say("SUCCESS\n").await
}
