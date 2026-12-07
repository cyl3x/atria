//! Giving the memory of a large decode back to the system.
//!
//! The runtime maps a buffer of 16 MiB or more on its own (`atria::configure_heap`); what a decode
//! frees in smaller pieces stays resident in the arenas until trimmed (docs/performance.md, "Cost
//! rules"). One `malloc_trim` after a large decode returns it.

/// The decoded bytes from which a decode is followed by a trim: a picture of 4 million pixels
/// (2560 by 1600), smaller ones free into the heap and are reused by the next.
const TRIM_FROM: u64 = 16 << 20;

/// Releases the freed memory of the decode that held `held` bytes, when that was large. Call it
/// on the blocking pool, after the decode's buffers are dropped: it takes the allocator's lock
/// and walks the heap.
pub(crate) fn after(held: u64) {
    after_with(held, trim);
}

fn after_with(held: u64, trim: impl FnOnce()) {
    if held >= TRIM_FROM {
        trim();
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[expect(
    unsafe_code,
    reason = "one libc call without pointers or preconditions"
)]
fn trim() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> std::ffi::c_int;
    }
    let started = std::time::Instant::now();
    // SAFETY: thread-safe, takes no pointers, and only returns free pages to the kernel.
    let released = unsafe { malloc_trim(0) };
    tracing::debug!(released, took = ?started.elapsed(), "heap trimmed after a large decode");
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim() {}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn only_a_large_decode_is_followed_by_a_trim() {
        let trims = Cell::new(0);
        after_with(TRIM_FROM - 1, || trims.update(|n| n + 1));
        assert_eq!(trims.get(), 0, "below the threshold");
        after_with(TRIM_FROM, || trims.update(|n| n + 1));
        assert_eq!(trims.get(), 1, "at it");
        after_with(0, || trims.update(|n| n + 1));
        assert_eq!(trims.get(), 1, "nothing decoded");
    }
}
