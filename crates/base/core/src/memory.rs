//! What a short-lived process that holds a secret does to keep it out of core dumps and swap:
//! [`protect_memory`] first thing, [`lock_pages`] on each buffer that will hold one.

use rustix::mm::mlock;
use rustix::process::{DumpableBehavior, set_dumpable_behavior};
use tracing::{debug, warn};

/// Keeps the process out of a core dump and out of other processes' reach.
///
/// Call it first thing in a helper process, before it reads a secret. Not being dumpable also
/// denies other processes of the user `ptrace` and `/proc/<pid>/mem`, and makes `/proc/self`
/// belong to root. A failure is logged and never returned.
///
/// It doesn't lock memory: `mlockall(MCL_FUTURE)` makes every later mapping count against
/// `RLIMIT_MEMLOCK` (8 MiB by default), and past it PAM can't load a module and a password hash
/// can't get its working memory, so a correct password fails. A buffer that holds a secret is
/// locked with [`lock_pages`] instead.
///
/// Use it only in a process of its own: it is irreversible.
pub fn protect_memory() {
    if let Err(error) = set_dumpable_behavior(DumpableBehavior::NotDumpable) {
        warn!(
            error = &error as &dyn std::error::Error,
            "the process stays dumpable"
        );
    }
}

/// Keeps the pages that hold `buffer` out of swap, best effort.
///
/// A failure (`RLIMIT_MEMLOCK` too low) is a debug line and the pages stay swappable. Call it on
/// a buffer before the secret is written into it. The pages stay locked until the process ends,
/// which costs a few pages of the limit and nothing else: it never locks a later mapping, so it
/// can't make an allocation fail.
///
/// Only the pages of `buffer` are locked, whatever else shares them. A copy made elsewhere (PAM,
/// a toolkit's text field) isn't.
pub fn lock_pages(buffer: &[u8]) {
    if buffer.is_empty() {
        return;
    }
    // SAFETY: the range is `buffer`'s, which is mapped; `mlock` only pins its pages in memory and
    // reads or writes none of them.
    #[expect(unsafe_code, reason = "rustix's mlock is unsafe; it only pins pages")]
    let locked = unsafe { mlock(buffer.as_ptr().cast_mut().cast(), buffer.len()) };
    if let Err(error) = locked {
        debug!(
            error = &error as &dyn std::error::Error,
            "a secret's pages aren't locked, so they may be swapped"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

    use super::*;

    const CHILD: &str = "PROTECT_MEMORY_TEST_CHILD";

    /// The process's address space in bytes.
    fn address_space() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let kib: u64 = status
            .lines()
            .find_map(|line| line.strip_prefix("VmSize:"))
            .and_then(|rest| rest.trim().trim_end_matches("kB").trim().parse().ok())
            .unwrap();
        kib * 1024
    }

    /// Runs in a child of `protecting_memory_leaves_later_mappings_alone`: with the limit just
    /// above what is mapped now (`mlockall` refuses a process that maps more than the limit, so a
    /// lower one would hide the problem), a 64 MiB buffer and a new thread still work. With
    /// `mlockall(CURRENT | FUTURE)` in `protect_memory` the buffer fails; that needs a hard limit
    /// above the test binary's address space, which a default desktop (8 MiB) doesn't have.
    #[test]
    fn child_with_a_low_memlock_limit() {
        if std::env::var_os(CHILD).is_none() {
            return;
        }
        // a hard limit below that stays: the test then can't tell an `mlockall` from none
        let limit = (address_space() + 1024 * 1024)
            .min(getrlimit(Resource::Memlock).maximum.unwrap_or(u64::MAX));
        let rlimit = Rlimit {
            current: Some(limit),
            maximum: Some(limit),
        };
        setrlimit(Resource::Memlock, rlimit).unwrap();
        protect_memory();
        let big = vec![1_u8; 64 * 1024 * 1024];
        lock_pages(&big[..4096]);
        assert_eq!(big.iter().map(|&b| u64::from(b)).sum::<u64>(), 64 << 20);
        std::thread::spawn(|| vec![2_u8; 8 * 1024 * 1024].len())
            .join()
            .unwrap();
    }

    #[test]
    fn protecting_memory_leaves_later_mappings_alone() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "memory::tests::child_with_a_low_memlock_limit"])
            .args(["--nocapture", "--test-threads", "1"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "the child test didn't run"
        );
    }
}
