//! The allocator's heap: giving freed memory back to the kernel, and reading its books.
//!
//! Compiling a config allocates several times what stays alive, and a window that unmaps or a
//! reload's old windows free what they held; glibc keeps the freed pages in the middle of its heap
//! resident until asked.
//!
//! A buffer of 16 MiB or more gets a mapping of its own, which `free` unmaps. Left dynamic, glibc
//! raises the threshold to each large buffer it frees, up to 32 MiB, so a full-screen buffer then
//! comes from an arena, where it stays resident when it ends up at the arena's top.

use std::time::Duration;

use atria_ipc::Heap;
use slint::{Timer, TimerMode};

/// How long after the last call to [`release_freed_soon`] the heap is trimmed: windows that go
/// together (a reload's, a window on every output) trim once, after the platform has dropped their
/// renderers and the services the data only they wanted.
const SOON: Duration = Duration::from_secs(1);

thread_local! {
    static RELEASE: Timer = Timer::default();
}

/// Fixes the allocator's mmap threshold, which turns off glibc's dynamic thresholds. Call it first
/// in `main`, while the trim threshold is still at its default. Does nothing where the allocator
/// isn't glibc's.
pub fn configure() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    glibc::set_mmap_threshold();
}

/// Releases the pages of the heap's free chunks. Call it once after a burst of temporary
/// allocations, such as compiling a config; it takes the allocator's lock and walks the heap, so
/// not per frame or per event. Does nothing where the allocator isn't glibc's.
pub(crate) fn release_freed() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    glibc::malloc_trim();
}

/// [`release_freed`] a second after the last call: once a window unmapped, or a reload dropped the
/// old config's windows. One wake-up per burst of calls, none at rest. UI thread only.
pub(crate) fn release_freed_soon() {
    RELEASE.with(|timer| timer.start(TimerMode::SingleShot, SOON, release_freed));
}

/// The allocator's books, or `None` where the allocator isn't glibc's. Takes the allocator's locks
/// and walks its free lists: read it when a config loads or a window is created, not per frame.
#[cfg_attr(
    all(target_os = "linux", target_env = "gnu"),
    expect(
        clippy::unnecessary_wraps,
        reason = "None where the allocator isn't glibc's"
    )
)]
pub(crate) fn usage() -> Option<Heap> {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    return Some(glibc::usage());
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    None
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[expect(
    unsafe_code,
    reason = "three libc calls without pointers or preconditions"
)]
mod glibc {
    use atria_ipc::Heap;

    /// `struct mallinfo2` of glibc 2.33 and later.
    #[repr(C)]
    struct MallInfo2 {
        arena: usize,
        ordblks: usize,
        smblks: usize,
        hblks: usize,
        hblkhd: usize,
        usmblks: usize,
        fsmblks: usize,
        uordblks: usize,
        fordblks: usize,
        keepcost: usize,
    }

    /// Below a full-screen buffer at 3840 by 2160 (33 MB).
    const MMAP_THRESHOLD: std::ffi::c_int = 16 << 20;
    const M_MMAP_THRESHOLD: std::ffi::c_int = -3;

    unsafe extern "C" {
        #[link_name = "mallopt"]
        fn raw_mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
        #[link_name = "malloc_trim"]
        fn raw_malloc_trim(pad: usize) -> std::ffi::c_int;
        #[link_name = "mallinfo2"]
        fn raw_mallinfo2() -> MallInfo2;
    }

    pub(super) fn set_mmap_threshold() {
        // SAFETY: takes integers only. The result isn't read: glibc accepts any threshold up to
        // 32 MiB.
        unsafe { raw_mallopt(M_MMAP_THRESHOLD, MMAP_THRESHOLD) };
    }

    pub(super) fn malloc_trim() {
        // SAFETY: thread-safe, takes no pointers, and only returns free pages to the kernel.
        let released = unsafe { raw_malloc_trim(0) };
        tracing::debug!(released, "heap trimmed");
    }

    pub(super) fn usage() -> Heap {
        // SAFETY: thread-safe, takes no arguments, and returns a struct by value.
        let info = unsafe { raw_mallinfo2() };
        Heap {
            in_use: widen(info.uordblks.saturating_add(info.hblkhd)),
            free: widen(info.fordblks),
        }
    }

    fn widen(bytes: usize) -> u64 {
        u64::try_from(bytes).unwrap_or(u64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn is_mapped(address: usize) -> bool {
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap_or_default();
        maps.lines().any(|line| {
            let range = line
                .split_whitespace()
                .next()
                .and_then(|r| r.split_once('-'));
            let parse = |hex| usize::from_str_radix(hex, 16).ok();
            range.is_some_and(|(start, end)| {
                parse(start)
                    .zip(parse(end))
                    .is_some_and(|(s, e)| (s..e).contains(&address))
            })
        })
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn a_buffer_above_the_threshold_is_unmapped_when_freed() {
        // The first large free makes glibc's threshold dynamic and raises it past 20 MiB; a buffer
        // below it then comes from an arena, which keeps the pages after the free.
        drop(std::hint::black_box(vec![1_u8; 20 << 20]));
        configure();
        let buffer = std::hint::black_box(vec![1_u8; 17 << 20]);
        let address = buffer.as_ptr() as usize;
        drop(buffer);
        assert!(
            !is_mapped(address),
            "the freed buffer's pages are still mapped"
        );
    }

    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    #[test]
    fn usage_follows_allocations() {
        // The books are the whole process's: tests on other threads free memory between the two
        // reads, which hides the block. Each read pair is a fair sample of whether `usage` sees an
        // allocation; a `usage` that doesn't fails every attempt.
        let followed = (0..50).any(|_| {
            let before = usage().expect("glibc").in_use;
            let block = std::hint::black_box(vec![1_u8; 32 << 20]);
            let during = usage().expect("glibc").in_use;
            drop(block);
            during >= before + (16 << 20)
        });
        assert!(followed, "in use never grew by the 32 MiB block");
    }
}
