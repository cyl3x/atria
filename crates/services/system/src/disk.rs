//! Disk usage from `statvfs`, read for the paths a counting window asks for.

use std::path::Path;

use rustix::io::Errno;

/// A filesystem's size in bytes, as `statvfs` counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Space {
    /// The filesystem's size.
    pub total: u64,
    /// `total` minus the free blocks, those only root may use included.
    pub used: u64,
    /// What an unprivileged user can still write.
    pub available: u64,
}

/// Why a path couldn't be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiskError {
    /// The path doesn't exist.
    Missing,
    /// The user may not look at the path.
    Denied,
    /// Anything else, with the system's words.
    Failed(Errno),
}

/// The sizes from `statvfs`'s block counts, which count blocks of `fragment` bytes. A count that
/// overflows saturates, and a filesystem reporting more free blocks than blocks has none used.
pub(crate) fn space(fragment: u64, blocks: u64, free: u64, available: u64) -> Space {
    let bytes = |count: u64| count.saturating_mul(fragment);
    Space {
        total: bytes(blocks),
        used: bytes(blocks.saturating_sub(free)),
        available: bytes(available),
    }
}

/// The filesystem `path` is on. It may wait on a hung network mount, so it runs on the blocking
/// pool.
pub(crate) fn read(path: &Path) -> Result<Space, DiskError> {
    let stat = rustix::fs::statvfs(path).map_err(|errno| match errno {
        Errno::NOENT | Errno::NOTDIR | Errno::NAMETOOLONG => DiskError::Missing,
        Errno::ACCESS | Errno::PERM => DiskError::Denied,
        other => DiskError::Failed(other),
    })?;
    // `f_frsize` is the unit of the counts; a filesystem that leaves it 0 means `f_bsize`
    let fragment = if stat.f_frsize == 0 {
        stat.f_bsize
    } else {
        stat.f_frsize
    };
    Ok(space(fragment, stat.f_blocks, stat.f_bfree, stat.f_bavail))
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn the_sizes_come_from_the_block_counts() {
        // 1000 blocks of 4 KiB, 300 free, 250 of them for a user
        assert_eq!(
            space(4096, 1000, 300, 250),
            Space {
                total: 4_096_000,
                used: 700 * 4096,
                available: 250 * 4096,
            }
        );
    }

    #[test]
    fn counts_that_overflow_or_contradict_saturate() {
        assert_eq!(space(u64::MAX, 2, 0, 0).total, u64::MAX);
        assert_eq!(space(512, 10, 20, 20).used, 0);
    }

    #[test]
    fn a_path_that_doesnt_exist_is_missing() {
        let dir = TempDir::new().unwrap();
        assert_eq!(
            read(&dir.path().join("none")).unwrap_err(),
            DiskError::Missing
        );
        assert_eq!(read(Path::new("")).unwrap_err(), DiskError::Missing);
    }

    #[test]
    fn a_directory_is_read() {
        let dir = TempDir::new().unwrap();
        let disk = read(dir.path()).unwrap();
        assert!(disk.total > 0);
        assert!(disk.used <= disk.total && disk.available <= disk.total);
    }
}
