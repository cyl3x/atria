//! What reaches the UI thread from elsewhere: file changes from the watcher, what services tell,
//! the requests they make of the platform, keybindings, and requests made by the config's own
//! code (showing a window) that must not run while the runtime is busy. One queue, drained by one
//! task on the UI thread.

use std::fmt;

use atria_core::ui::Job;
use atria_framework::Changes;
use atria_ipc as ipc;
use atria_wayland::KeyLocks;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::services::Update;

/// A request for the runtime, handled on the UI thread in the order sent.
pub(crate) enum Command {
    /// Files changed on disk.
    Reload(Changes),
    /// The config asked to reload (`Shell.reload()`): refused while the previous reload settles.
    ReloadAsked,
    /// Show the windows that start hidden with this namespace, or the instance on an output.
    Show(String, Option<String>),
    /// Show them and hand them an argument (`Surface.argument`).
    ShowWith(String, String),
    /// Hide them, or the instance on an output.
    Hide(String, Option<String>),
    /// Show them if hidden, hide them otherwise, or the instance on an output.
    Toggle(String, Option<String>),
    /// Their `shown-while` changed: show or hide them as it holds when this runs, so a change that
    /// comes back before it (false, then true again, in one batch) leaves them as they were. The
    /// output is the instance's, for a per-output window.
    Follow(String, Option<String>),
    /// What `atria msg` could ask, from a keybinding: `bindsym … nop atria call NAME`.
    Request(ipc::Request),
    /// What a run of the service at `service` (its index in the registry) told.
    Service {
        service: usize,
        run: u64,
        update: Update,
    },
    /// A watched attempt of the service at this index changed, or one of its waiting calls has
    /// waited its bound.
    Attempts(usize),
    /// A service's request of the UI thread's platform.
    Ui(Job),
    /// The lock keys the keyboards' LEDs show.
    KeyLocks(KeyLocks),
    /// A reload's windows have drawn: send the demand held since the swap of the freeze with
    /// this number, unless a later reload froze it again.
    Thaw(u64),
    /// The first load's windows have drawn: compile and add the windows that start hidden.
    FinishLoad,
    /// A window drew a frame: walk the `Logic` windows, whose `if`s what changed it may toggle.
    Walk,
    /// A call to a hidden window ran: end its hold, after the commands its handler queued.
    Release(u64),
    /// A window's placement changed, for example because it's bound to a setting.
    PlacementChanged,
    /// A window that was asked to hide has lingered for its `linger`: unmap it.
    LingerEnded,
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reload(changes) => f.debug_tuple("Reload").field(changes).finish(),
            Self::ReloadAsked => f.write_str("ReloadAsked"),
            Self::Show(namespace, output) => f
                .debug_tuple("Show")
                .field(namespace)
                .field(output)
                .finish(),
            Self::ShowWith(namespace, argument) => f
                .debug_tuple("ShowWith")
                .field(namespace)
                .field(argument)
                .finish(),
            Self::Hide(namespace, output) => f
                .debug_tuple("Hide")
                .field(namespace)
                .field(output)
                .finish(),
            Self::Toggle(namespace, output) => f
                .debug_tuple("Toggle")
                .field(namespace)
                .field(output)
                .finish(),
            Self::Follow(namespace, output) => f
                .debug_tuple("Follow")
                .field(namespace)
                .field(output)
                .finish(),
            Self::Request(request) => f.debug_tuple("Request").field(request).finish(),
            Self::Service {
                service,
                run,
                update,
            } => f
                .debug_struct("Service")
                .field("service", service)
                .field("run", run)
                .field("update", update)
                .finish(),
            Self::Attempts(service) => f.debug_tuple("Attempts").field(service).finish(),
            Self::Ui(_) => f.write_str("Ui"),
            Self::KeyLocks(locks) => f.debug_tuple("KeyLocks").field(locks).finish(),
            Self::Thaw(freeze) => f.debug_tuple("Thaw").field(freeze).finish(),
            Self::FinishLoad => f.write_str("FinishLoad"),
            Self::Walk => f.write_str("Walk"),
            Self::PlacementChanged => f.write_str("PlacementChanged"),
            Self::Release(hold) => f.debug_tuple("Release").field(hold).finish(),
            Self::LingerEnded => f.write_str("LingerEnded"),
        }
    }
}

/// The sending side, for any thread. A send after the runtime stopped is logged and dropped.
#[derive(Debug, Clone)]
pub(crate) struct Commands(UnboundedSender<Command>);

impl Commands {
    pub(crate) fn new() -> (Self, UnboundedReceiver<Command>) {
        let (sender, receiver) = unbounded_channel();
        (Self(sender), receiver)
    }

    pub(crate) fn send(&self, command: Command) {
        if self.0.send(command).is_err() {
            tracing::debug!("the runtime stopped taking commands");
        }
    }
}

/// Which commands of a batch a later one makes pointless: a service's change that a later change
/// of the same run follows with only service updates between. A change carries no value, and the
/// UI thread reads the latest state and availability together, so no kind of update replaces
/// another's. Never across another command (a handler or a request sees the state it saw when
/// it was queued), and never an event.
pub(crate) fn superseded(batch: &[Command]) -> Vec<bool> {
    let mut flags = vec![false; batch.len()];
    let mut later: Vec<(usize, u64)> = Vec::new();
    for (index, command) in batch.iter().enumerate().rev() {
        let Command::Service {
            service,
            run,
            update,
        } = command
        else {
            later.clear();
            continue;
        };
        if !matches!(update, Update::Changed) {
            continue;
        }
        let key = (*service, *run);
        if later.contains(&key) {
            if let Some(flag) = flags.get_mut(index) {
                *flag = true;
            }
        } else {
            later.push(key);
        }
    }
    flags
}

/// Parses what follows `nop atria` in a sway binding: the words of `atria msg` that name a
/// request (`reload`, `quit`, `show NAMESPACE [ARGUMENT]`, `hide|toggle NAMESPACE`,
/// `call NAME [ARG...]`, `list`, `stats`, `status`). `show`, `hide` and `toggle` take
/// `--output NAME` or `--output=NAME` anywhere after the word; `atria msg`'s other options
/// (`--json`, `--wait`) aren't taken.
pub(crate) fn binding(line: &str) -> Result<ipc::Request, String> {
    let mut words: Vec<&str> = line.split_whitespace().collect();
    let mut output = None;
    if matches!(words.first(), Some(&("show" | "hide" | "toggle"))) {
        output = take_output(&mut words)
            .map_err(|()| format!("`--output` needs an output name in `{line}`"))?;
    }
    let namespace = |rest: &[&str]| match rest {
        [namespace] => Ok((*namespace).to_owned()),
        _ => Err(format!("expected one namespace in `{line}`")),
    };
    match words.as_slice() {
        ["reload"] => Ok(ipc::Request::Reload),
        ["quit"] => Ok(ipc::Request::Quit),
        ["list"] => Ok(ipc::Request::List),
        ["stats"] => Ok(ipc::Request::Stats),
        ["status"] => Ok(ipc::Request::Status),
        ["show", namespace, argument] => Ok(ipc::Request::Show {
            namespace: (*namespace).to_owned(),
            argument: (*argument).to_owned(),
            output,
        }),
        ["show", rest @ ..] => namespace(rest).map(|namespace| ipc::Request::Show {
            namespace,
            argument: String::new(),
            output,
        }),
        ["hide", rest @ ..] => {
            namespace(rest).map(|namespace| ipc::Request::Hide { namespace, output })
        }
        ["toggle", rest @ ..] => {
            namespace(rest).map(|namespace| ipc::Request::Toggle { namespace, output })
        }
        ["call", name, args @ ..] => Ok(ipc::Request::Call {
            name: (*name).to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            wait: false,
        }),
        _ => Err(format!("not a request: `{line}`")),
    }
}

/// Removes `--output NAME` or `--output=NAME` from `words` and returns the name: `None` without
/// the option, `Err` when it names no output.
fn take_output(words: &mut Vec<&str>) -> Result<Option<String>, ()> {
    let Some(place) = words
        .iter()
        .position(|word| *word == "--output" || word.starts_with("--output="))
    else {
        return Ok(None);
    };
    let word = words.remove(place);
    let name = match word.strip_prefix("--output=") {
        Some(name) => name,
        None if place < words.len() => words.remove(place),
        None => "",
    };
    if name.is_empty() {
        Err(())
    } else {
        Ok(Some(name.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(service: usize) -> Command {
        Command::Service {
            service,
            run: 1,
            update: Update::Changed,
        }
    }

    fn event(service: usize) -> Command {
        Command::Service {
            service,
            run: 1,
            update: Update::Event(Box::new(0_u32)),
        }
    }

    #[test]
    fn a_run_of_changes_of_one_service_applies_the_last() {
        let batch = [changed(0), changed(0), changed(0)];
        assert_eq!(superseded(&batch), [true, true, false]);
    }

    #[test]
    fn every_event_is_delivered() {
        let batch = [event(0), event(0), changed(0), changed(0)];
        assert_eq!(superseded(&batch), [false, false, true, false]);
    }

    #[test]
    fn interleaved_services_each_apply_their_last() {
        let batch = [changed(0), changed(1), changed(0), changed(1), changed(2)];
        assert_eq!(superseded(&batch), [true, true, false, false, false]);
    }

    #[test]
    fn another_command_between_two_changes_keeps_both() {
        let batch = [changed(0), Command::Thaw(1), changed(0), changed(0)];
        assert_eq!(superseded(&batch), [false, false, true, false]);
    }

    #[test]
    fn a_new_run_is_another_key() {
        let batch = [
            changed(0),
            Command::Service {
                service: 0,
                run: 2,
                update: Update::Changed,
            },
        ];
        assert_eq!(superseded(&batch), [false, false]);
        assert_eq!(superseded(&[]), Vec::<bool>::new());
    }

    #[test]
    fn bindings_take_what_msg_takes() {
        assert_eq!(
            binding("call switcher-next").unwrap(),
            ipc::Request::Call {
                name: "switcher-next".into(),
                args: vec![],
                wait: false,
            }
        );
        assert_eq!(
            binding("toggle panel").unwrap(),
            ipc::Request::Toggle {
                namespace: "panel".into(),
                output: None,
            }
        );
        assert_eq!(
            binding("show panel network").unwrap(),
            ipc::Request::Show {
                namespace: "panel".into(),
                argument: "network".into(),
                output: None,
            }
        );
        assert!(binding("dance").is_err());
    }

    #[test]
    fn bindings_take_an_output_for_show_hide_and_toggle() {
        let on = |name: &str| Some(name.to_owned());
        assert_eq!(
            binding("show panel --output DP-1").unwrap(),
            ipc::Request::Show {
                namespace: "panel".into(),
                argument: String::new(),
                output: on("DP-1"),
            }
        );
        assert_eq!(
            binding("show --output=DP-1 panel network").unwrap(),
            ipc::Request::Show {
                namespace: "panel".into(),
                argument: "network".into(),
                output: on("DP-1"),
            }
        );
        assert_eq!(
            binding("hide panel --output eDP-1").unwrap(),
            ipc::Request::Hide {
                namespace: "panel".into(),
                output: on("eDP-1"),
            }
        );
        assert_eq!(
            binding("toggle --output eDP-1 panel").unwrap(),
            ipc::Request::Toggle {
                namespace: "panel".into(),
                output: on("eDP-1"),
            }
        );
        assert!(binding("show panel --output").is_err());
        assert!(binding("show panel --output=").is_err());
        // not an option of `call`: its arguments are the handler's
        assert_eq!(
            binding("call volume --output DP-1").unwrap(),
            ipc::Request::Call {
                name: "volume".into(),
                args: vec!["--output".into(), "DP-1".into()],
                wait: false,
            }
        );
    }
}
