//! `headless-input`: keyboard and pointer input for the headless test session.
//!
//! It keeps one virtual keyboard and one virtual pointer for a whole list of steps, so a key held
//! in one step is still held while the pointer moves in the next. It only runs inside the session
//! (`headless input STEP…`, docs/testing.md) and only connects to a display inside it. The devices
//! are the library's ([`atria_headless_input`]).
//!
//! `serve SOCKET` keeps the devices for a whole walk instead (`headless keyboard --hold`), and
//! `--via SOCKET STEP…` hands steps to it, so the seat's keyboard is the same one for every call.

mod steps;

use std::env;
use std::error::Error as _;
use std::ffi::OsString;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use atria_headless_input::{Devices, key_checker};

use steps::Step;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error(transparent)]
    Input(#[from] atria_headless_input::Error),
    #[error("argument {argument:?} is not unicode")]
    NotUnicode { argument: OsString },
    #[error("{operation} {path}")]
    Socket {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{0}")]
    Served(String),
    #[error("no steps given; steps: {}", steps::GRAMMAR)]
    NoSteps,
    #[error("unknown step {word:?}; steps: {}", steps::GRAMMAR)]
    UnknownStep { word: String },
    #[error("{step} needs {operand}")]
    MissingOperand {
        step: &'static str,
        operand: &'static str,
    },
    #[error("{step}: invalid number {value:?}")]
    InvalidNumber {
        step: &'static str,
        value: String,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(&error);
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Error> {
    let arguments = env::args_os()
        .skip(1)
        .map(|argument| {
            argument
                .into_string()
                .map_err(|argument| Error::NotUnicode { argument })
        })
        .collect::<Result<Vec<_>, _>>()?;
    match arguments.as_slice() {
        [serve, socket] if serve == "serve" => serve_steps(&PathBuf::from(socket)),
        [via, socket, steps @ ..] if via == "--via" => send_steps(&PathBuf::from(socket), steps),
        _ => {
            // every step is checked before the devices exist, so a typo sends nothing
            let steps = steps::parse(&arguments, key_checker()?)?;
            let mut devices = Devices::connect()?;
            let performed = perform_all(&mut devices, &steps);
            let finished = devices.finish();
            performed.and(finished.map_err(Error::from))
        }
    }
}

fn perform_all(devices: &mut Devices, steps: &[Step]) -> Result<(), Error> {
    for step in steps {
        if let Step::Move { x, y } = *step {
            devices.check_point(x, y)?;
        }
    }
    // each step reaches the compositor before the next, so a sleep separates them in time
    steps.iter().try_for_each(|step| perform(devices, step))
}

/// Keeps the devices until killed and takes one list of steps per connection, answering `ok` or
/// the error. Held keys are let go after each list, as the end of a plain run does.
fn serve_steps(socket: &Path) -> Result<(), Error> {
    let check_key = key_checker()?;
    let mut devices = Devices::connect()?;
    let socket_error = |operation| {
        move |source| Error::Socket {
            operation,
            path: socket.to_owned(),
            source,
        }
    };
    // a socket left by a killed process
    let _stale = fs::remove_file(socket);
    let listener = UnixListener::bind(socket).map_err(socket_error("binding"))?;
    for stream in listener.incoming() {
        let mut stream = stream.map_err(socket_error("accepting on"))?;
        let mut request = String::new();
        let outcome = stream
            .read_to_string(&mut request)
            .map_err(socket_error("reading from"))
            .and_then(|_| {
                let arguments: Vec<String> = request.lines().map(str::to_owned).collect();
                let steps = steps::parse(&arguments, &check_key)?;
                devices.refresh_layout()?;
                let performed = perform_all(&mut devices, &steps);
                performed.and(devices.release_all().map_err(Error::from))
            });
        let reply = match outcome {
            Ok(()) => "ok".to_owned(),
            Err(error) => message(&error),
        };
        // a client that left has nothing to be told
        let _told = stream.write_all(reply.as_bytes());
    }
    Ok(())
}

fn send_steps(socket: &Path, steps: &[String]) -> Result<(), Error> {
    let socket_error = |operation| {
        move |source| Error::Socket {
            operation,
            path: socket.to_owned(),
            source,
        }
    };
    let mut stream = UnixStream::connect(socket).map_err(socket_error("connecting to"))?;
    stream
        .write_all(steps.join("\n").as_bytes())
        .map_err(socket_error("writing to"))?;
    stream
        .shutdown(std::net::Shutdown::Write)
        .map_err(socket_error("writing to"))?;
    let mut reply = String::new();
    stream
        .read_to_string(&mut reply)
        .map_err(socket_error("reading from"))?;
    if reply == "ok" {
        Ok(())
    } else {
        Err(Error::Served(reply))
    }
}

fn perform(devices: &mut Devices, step: &Step) -> Result<(), Error> {
    match step {
        Step::Press(key) => devices.press(key),
        Step::Release(key) => devices.release(key),
        Step::Key(key) => devices.key(key),
        Step::Move { x, y } => devices.move_to(*x, *y),
        Step::Click(button) => devices.click(*button),
        Step::Down(button) => devices.down(*button),
        Step::Up(button) => devices.up(*button),
        Step::Scroll(steps) => devices.scroll(*steps),
        Step::Sleep(duration) => {
            pause(*duration);
            Ok(())
        }
    }
    .map_err(Error::from)
}

#[expect(
    clippy::disallowed_methods,
    reason = "a run is a script of timed steps, and none of its objects gets events that need an answer"
)]
fn pause(duration: Duration) {
    std::thread::sleep(duration);
}

fn message(error: &Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

#[expect(
    clippy::print_stderr,
    reason = "a command-line tool reports its failure on stderr"
)]
fn report(error: &Error) {
    eprintln!("headless-input: {}", message(error));
}
