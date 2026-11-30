//! The `atria-lock-auth` program: one conversation of one authentication method of the lock
//! screen, in a process of its own. The lock service starts it with `--method [--passive] SERVICE`
//! (atria-lock's [`helper`] module has the contract).
//!
//! PAM's messages leave as lines on standard output (`info TEXT`, `error TEXT`) and its questions
//! as `prompt hidden TEXT` and `prompt visible TEXT`; the answer to a question is one line on
//! standard input, never in the environment or on a command line. A passive method fails every
//! question at once. The program protects its memory first (not dumpable), reads an answer into a
//! wiped buffer whose pages stay out of swap, looks up the user of its own uid through the name
//! service (never `$USER`), and asks PAM's `authenticate` with the conversation rules of the lock.
//! The code blocks and has no runtime: PAM's modules may block for as long as they like, and the
//! service stops the process at its deadline.
//!
//! The process ends when the shell does, so a shell that is killed leaves no PAM module holding a
//! reader: a thread of the helper waits for the parent's pidfd and for standard output's reader to
//! close (which also covers a helper re-parented to a subreaper before it looked at its parent),
//! and kills the process, and its group when it leads one, so that a module's own children end
//! too. Closing the pipes is also how the service stops the helper: a program `pam_exec` runs in
//! a session of its own survives a kill of the group, and ends here. `PR_SET_PDEATHSIG` would
//! follow the parent's *thread*, which for the lock service is a thread of tokio's blocking pool
//! that ends after ten idle seconds, with a conversation under way.
//!
//! The answer is the exit code, which atria-lock's [`helper`] module defines for both sides:
//!
//! - 0: authenticated;
//! - 1: refused: a wrong answer, a locked account, a user PAM doesn't know;
//! - 2: no answer: PAM broke, a passive method was asked a question, an answer couldn't be read
//!   (nothing, too long, not text), the arguments were wrong, or the parent was gone;
//! - 3: the stack can't check now (no reader, nothing enrolled).
//!
//! A crash or a kill has no code of its own: the service reads it as 2. [`run`] installs no log
//! subscriber: the binary's `main` does, first. Nothing it logs contains an answer.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Write as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::path::Path;
use std::process::ExitCode;
use std::sync::LazyLock;

use atria_core::Secret;
use atria_core::{error_chain, lock_pages, protect_memory};
use atria_lock::MessageKind;
use atria_lock::helper::{self, MethodEnd};
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;
use rustix::process::{
    Pid, PidfdFlags, Signal, getpgrp, getpid, getppid, kill_process, kill_process_group, pidfd_open,
};
use tracing::{error, warn};
use zeroize::Zeroizing;

use crate::pam;

/// The longest password accepted, in bytes. PAM's own limit for an answer is 512.
const MAX_PASSWORD: usize = 1024;

/// Why the password couldn't be read from standard input.
#[derive(Debug, thiserror::Error)]
enum ReadError {
    #[error("nothing on standard input")]
    Empty,
    #[error("the password is longer than {MAX_PASSWORD} bytes")]
    TooLong,
    #[error("the password isn't text")]
    NotText,
    #[error("reading standard input")]
    Io(#[source] io::Error),
}

/// Runs the program with the command line after its name, and returns its exit code (see the
/// module docs).
#[must_use]
pub fn run(arguments: impl IntoIterator<Item = OsString>) -> ExitCode {
    protect_memory();
    if !ends_with_parent() {
        return ExitCode::from(helper::FAILED);
    }
    let arguments: Vec<OsString> = arguments.into_iter().collect();
    match arguments.split_first() {
        Some((flag, rest)) if flag == helper::METHOD => ExitCode::from(method(rest).exit_code()),
        _ => {
            error!("usage: atria-lock-auth --method [--passive] PAM-SERVICE");
            ExitCode::from(helper::FAILED)
        }
    }
}

/// Makes this process end when its parent process does, and says whether the parent is still there:
/// one that ended before this ran leaves an orphan nothing can reach, and nobody reads its answer.
/// Where the watch can't be set up the helper goes on without it: a password must work.
fn ends_with_parent() -> bool {
    let Some(parent) = getppid().filter(|parent| !parent.is_init()) else {
        error!("the parent is gone");
        return false;
    };
    let pidfd = pidfd_open(parent, PidfdFlags::empty())
        .inspect_err(|error| {
            warn!(
                error = error_chain(error),
                "not watching the parent process: only standard output tells when the shell is gone"
            );
        })
        .ok();
    let stdout = io::stdout().as_fd().try_clone_to_owned().ok();
    // the helper has no runtime: one thread that sleeps in poll until the parent is gone
    let watch = std::thread::Builder::new()
        .name("parent-watch".to_owned())
        .spawn(move || {
            wait_for_the_parent(pidfd.as_ref(), stdout.as_ref());
            end_with_the_children();
        });
    if let Err(error) = watch {
        warn!(
            error = error_chain(&error),
            "not watching the parent: an orphan would run to its end"
        );
    }
    true
}

/// Returns when the parent process has ended (its pidfd is readable) or when standard output's
/// read end is closed (`POLLERR`: the shell, or whoever reads the helper, is gone). The second
/// covers a helper that was re-parented to a subreaper before it looked at its parent, which the
/// first can't see.
fn wait_for_the_parent(pidfd: Option<&OwnedFd>, stdout: Option<&OwnedFd>) {
    let mut watched = Vec::new();
    if let Some(pidfd) = pidfd {
        watched.push(PollFd::new(pidfd, PollFlags::IN));
    }
    if let Some(stdout) = stdout {
        watched.push(PollFd::new(stdout, PollFlags::empty()));
    }
    while !watched.is_empty() {
        match poll(&mut watched, None) {
            Err(Errno::INTR) => {}
            Err(_) => return,
            Ok(_) => {
                let gone = PollFlags::IN | PollFlags::ERR | PollFlags::HUP;
                if watched.iter().any(|fd| fd.revents().intersects(gone)) {
                    return;
                }
                // a closed descriptor (`NVAL`) says nothing about the reader: stop watching it
                watched.retain(|fd| !fd.revents().contains(PollFlags::NVAL));
            }
        }
    }
    // nothing could be watched: stay out of the way until the process ends
    loop {
        std::thread::park();
    }
}

/// Kills the process's descendants and then the process, and its group too when it leads one (the
/// lock service starts the helper as a group leader): a module's programs (`pam_exec`'s, howdy's)
/// end with it. `pam_exec` puts its program in a session of its own, so the group alone misses it,
/// and the tree under this process finds it.
///
/// SIGKILL: nothing of a helper under way is worth a clean end, and a module may ignore the rest.
fn end_with_the_children() {
    for descendant in descendants() {
        // a process that ended meanwhile is what this wants
        let _gone = kill_process(descendant, Signal::KILL);
    }
    let group = getpgrp();
    // if even this fails the process still ends when PAM does, which is all there is to do
    let _gone = if group == getpid() {
        kill_process_group(group, Signal::KILL)
    } else {
        kill_process(getpid(), Signal::KILL)
    };
}

/// The processes below this one, children first.
fn descendants() -> Vec<Pid> {
    below(getpid().as_raw_nonzero().get().unsigned_abs())
        .into_iter()
        .filter_map(|pid| i32::try_from(pid).ok().and_then(Pid::from_raw))
        .collect()
}

/// The processes below `root`, children first: the walk down from `root` where the kernel lists
/// children, the scan of `/proc` where it doesn't. The walk reads only this tree, so it stays
/// quick on a loaded machine with many processes, where the scan can take longer than the
/// helper's patience and finds a late child too late.
fn below(root: u32) -> Vec<u32> {
    // the main thread's `children` file exists when the kernel has `CONFIG_PROC_CHILDREN`
    static LISTS_CHILDREN: LazyLock<bool> = LazyLock::new(|| {
        Path::new(&format!("/proc/self/task/{}/children", std::process::id())).exists()
    });
    if *LISTS_CHILDREN {
        walk(root)
    } else {
        scan(root)
    }
}

/// The children of `pid`, from the `children` file of each of its threads: a child is listed
/// under the thread that created it. A process that ended meanwhile has none.
fn children_of(pid: u32) -> Vec<u32> {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    tasks
        .filter_map(Result::ok)
        .filter_map(|task| std::fs::read_to_string(task.path().join("children")).ok())
        .flat_map(|children| {
            children
                .split_whitespace()
                .filter_map(|child| child.parse().ok())
                .collect::<Vec<u32>>()
        })
        .collect()
}

/// The tree below `root` by `children`, children first (the reverse of the order found).
fn tree(root: u32, mut children: impl FnMut(u32) -> Vec<u32>) -> Vec<u32> {
    let mut found = vec![root];
    let mut next = 0;
    while let Some(&current) = found.get(next) {
        next += 1;
        for child in children(current) {
            if !found.contains(&child) {
                found.push(child);
            }
        }
    }
    found.into_iter().skip(1).rev().collect()
}

/// The tree below `root` from the `children` files, which list only that tree.
fn walk(root: u32) -> Vec<u32> {
    tree(root, children_of)
}

/// The tree below `root` from the parent of every process in `/proc`, for a kernel without the
/// `children` files.
fn scan(root: u32) -> Vec<u32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let parents: Vec<(u32, u32)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            // the name is in parentheses and may hold spaces: the fields start after the last one
            let (_, rest) = stat.rsplit_once(')')?;
            let parent: u32 = rest.split_whitespace().nth(1)?.parse().ok()?;
            Some((pid, parent))
        })
        .collect();
    tree(root, |current| {
        parents
            .iter()
            .filter(|(_, parent)| *parent == current)
            .map(|(pid, _)| *pid)
            .collect()
    })
}

/// One method of the lock: `[--passive] SERVICE`. Questions go out as `prompt` lines and an answer
/// is one line on standard input.
fn method(arguments: &[OsString]) -> MethodEnd {
    let (passive, rest) = match arguments.split_first() {
        Some((flag, rest)) if flag == helper::PASSIVE => (true, rest),
        _ => (false, arguments),
    };
    let [service] = rest else {
        error!("usage: atria-lock-auth --method [--passive] PAM-SERVICE");
        return MethodEnd::Failed;
    };
    let Some(service) = service.to_str() else {
        return MethodEnd::Failed;
    };
    let user = match helper::current_user() {
        Ok(user) => user,
        Err(reason) => {
            error!(reason, "can't tell whose factor to check");
            return MethodEnd::Failed;
        }
    };
    pam::method(service, &user, passive, print_message, |echo, text| {
        let mut out = io::stdout().lock();
        writeln!(out, "{}", helper::prompt_line(echo, text))
            .and_then(|()| out.flush())
            .ok()?;
        drop(out);
        read_stdin().ok()
    })
}

/// One message as a line on standard output, at once: the service shows it while PAM waits.
fn print_message(kind: MessageKind, text: &str) {
    let mut out = io::stdout().lock();
    // a service that stopped reading is gone or killing this process; the verdict is the exit code
    let _unread = writeln!(out, "{}", helper::message_line(kind, text)).and_then(|()| out.flush());
}

/// An answer from standard input, read from a duplicate of its descriptor: `Stdin` keeps a
/// buffer that can't be wiped.
fn read_stdin() -> Result<Secret, ReadError> {
    let descriptor = io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(ReadError::Io)?;
    read_password(File::from(descriptor))
}

/// One line from `input`: its first, without the newline, or all of it when it has none. The
/// bytes pass through a wiped buffer of a fixed size, so no growing buffer leaves copies behind.
fn read_password(mut input: impl Read) -> Result<Secret, ReadError> {
    // one more than the longest password: room for its newline
    let mut buffer = Zeroizing::new([0_u8; MAX_PASSWORD + 1]);
    lock_pages(buffer.as_slice());
    let mut length = 0;
    let end = loop {
        let free = buffer.get_mut(length..).unwrap_or_default();
        if free.is_empty() {
            return Err(ReadError::TooLong);
        }
        match input.read(free) {
            Ok(0) => break length,
            Ok(read) => {
                let from = length;
                length += read;
                let received = buffer.get(from..length).unwrap_or_default();
                if let Some(newline) = received.iter().position(|&byte| byte == b'\n') {
                    break from + newline;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(ReadError::Io(error)),
        }
    };
    if end == 0 && length == 0 {
        return Err(ReadError::Empty);
    }
    let line = buffer.get(..end).unwrap_or_default();
    let secret = std::str::from_utf8(line)
        .map(Secret::from)
        .map_err(|_invalid| ReadError::NotText)?;
    lock_pages(secret.expose().as_bytes());
    Ok(secret)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn read(bytes: &[u8]) -> Result<Secret, ReadError> {
        read_password(bytes)
    }

    #[test]
    fn a_line_is_the_password_without_its_newline() {
        assert_eq!(read(b"hunter2\n").unwrap().expose(), "hunter2");
    }

    #[test]
    fn a_missing_newline_ends_at_the_end_of_input() {
        assert_eq!(read(b"hunter2").unwrap().expose(), "hunter2");
    }

    #[test]
    fn what_follows_the_first_line_is_ignored() {
        assert_eq!(read(b"hunter2\nsecond\n").unwrap().expose(), "hunter2");
    }

    #[test]
    fn an_empty_line_is_an_empty_password_for_pam_to_refuse() {
        assert!(read(b"\n").unwrap().is_empty());
    }

    #[test]
    fn nothing_on_standard_input_is_no_password() {
        assert_matches!(read(b""), Err(ReadError::Empty));
    }

    #[test]
    fn the_longest_password_fits_and_one_more_byte_does_not() {
        let longest = "a".repeat(MAX_PASSWORD);
        let mut line = longest.clone().into_bytes();
        line.push(b'\n');
        assert_eq!(read(&line).unwrap().expose(), longest);
        assert_eq!(read(longest.as_bytes()).unwrap().expose(), longest);

        let mut too_long = line;
        too_long.insert(0, b'a');
        assert_matches!(read(&too_long), Err(ReadError::TooLong));
        assert_matches!(
            read(&vec![b'a'; 10 * MAX_PASSWORD]),
            Err(ReadError::TooLong)
        );
    }

    #[test]
    fn a_password_that_isnt_text_is_refused() {
        assert_matches!(read(b"\xff\xfe\n"), Err(ReadError::NotText));
    }

    #[test]
    fn a_line_that_arrives_in_pieces_is_put_together() {
        struct Pieces<'a>(Vec<&'a [u8]>);
        impl Read for Pieces<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if self.0.is_empty() {
                    return Ok(0);
                }
                let piece = self.0.remove(0);
                buffer[..piece.len()].copy_from_slice(piece);
                Ok(piece.len())
            }
        }
        let pieces = Pieces(vec![b"hun", b"ter", b"2\nlater"]);
        assert_eq!(read_password(pieces).unwrap().expose(), "hunter2");
    }

    #[test]
    fn a_read_error_is_an_error() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("broken"))
            }
        }
        assert_matches!(read_password(Broken), Err(ReadError::Io(_)));
    }

    #[test]
    fn arguments_other_than_a_method_and_one_service_fail() {
        for arguments in [
            vec![],
            vec!["other"],
            vec!["--method"],
            vec!["--method", "--passive"],
            vec!["--method", "a", "b"],
            vec!["--method", "--passive", "a", "b"],
        ] {
            let arguments: Vec<OsString> = arguments.into_iter().map(OsString::from).collect();
            // the arguments are checked before PAM or the parent is looked at
            let ended = match arguments.split_first() {
                Some((flag, rest)) if flag == helper::METHOD => method(rest),
                _ => MethodEnd::Failed,
            };
            assert_eq!(ended, MethodEnd::Failed, "{arguments:?}");
        }
    }

    /// Starts a shell with a child, a child that holds a grandchild, and a child in a session of
    /// its own, beside a process that isn't below it; runs `find` on the shell; stops what it
    /// started, by PID; and checks the answer: the four below the shell, children first.
    fn check_family(find: fn(u32) -> Vec<u32>) {
        use std::io::{BufRead as _, BufReader};
        use std::process::{Command, Stdio};
        // each process says its PID on the shell's standard output, a pipe this test reads
        let script = "sleep 60 & echo a $!\n\
            sh -c 'sleep 60 & echo c $!; wait' & echo b $!\n\
            setsid sleep 60 & echo d $!\n\
            wait";
        let mut shell = Command::new("sh")
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut other = Command::new("sleep").arg("60").spawn().unwrap();
        let output = BufReader::new(shell.stdout.take().unwrap());
        let mut pids = std::collections::HashMap::new();
        for line in output.lines().take(4) {
            let line = line.unwrap();
            let (name, pid) = line.split_once(' ').unwrap();
            pids.insert(name.to_owned(), pid.parse::<u32>().unwrap());
        }
        let [a, b, c, d] = ["a", "b", "c", "d"].map(|name| pids[name]);
        let found = find(shell.id());
        let _gone = (shell.kill(), other.kill());
        for pid in [a, b, c, d] {
            let _gone = Pid::from_raw(i32::try_from(pid).unwrap())
                .map(|pid| kill_process(pid, Signal::KILL));
        }
        let _reaped = (shell.wait(), other.wait());

        let mut sorted = found.clone();
        sorted.sort_unstable();
        let mut expected = vec![a, b, c, d];
        expected.sort_unstable();
        assert_eq!(sorted, expected, "{found:?}");
        let at = |pid| found.iter().position(|&found| found == pid).unwrap();
        assert!(at(c) < at(b), "children first: {found:?}");
    }

    #[test]
    fn the_walk_finds_the_tree_below_a_process_and_nothing_else() {
        check_family(walk);
    }

    #[test]
    fn the_scan_finds_the_tree_below_a_process_and_nothing_else() {
        check_family(scan);
    }
}
