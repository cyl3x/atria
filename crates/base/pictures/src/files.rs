//! Reading files named by untrusted strings: regular files only, under a size cap, never waiting.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use rustix::fs::{FileType, Mode, OFlags};

/// The largest SVG read.
pub const SVG_CAP: u64 = 4 << 20;
/// The largest raster picture read.
pub const RASTER_CAP: u64 = 16 << 20;
/// The largest desktop entry read.
pub const ENTRY_CAP: u64 = 256 << 10;

/// The contents of the regular file at `path`, or `None` when it's anything else (a FIFO, a
/// device, a directory), larger than `cap` bytes, or unreadable. A symlink counts as what it
/// points to.
///
/// Checks the type before opening, so a device or FIFO is never opened: opening a terminal device
/// without `O_NOCTTY` can make it the shell's controlling terminal, and its hangup then ends the
/// shell. The type is checked again on the descriptor, so a swap between the two can't matter.
/// Opens with `O_NONBLOCK` so such a swap to a FIFO without a writer still returns at once instead
/// of blocking a thread of the blocking pool.
pub fn read_regular(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let named = rustix::fs::stat(path).ok()?;
    if FileType::from_raw_mode(named.st_mode) != FileType::RegularFile {
        return None;
    }
    let fd = rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .ok()?;
    let stat = rustix::fs::fstat(&fd).ok()?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || u64::try_from(stat.st_size).ok()? > cap
    {
        return None;
    }
    let mut data = Vec::new();
    // the file may grow after fstat: the cap holds on what is read
    File::from(fd)
        .take(cap.saturating_add(1))
        .read_to_end(&mut data)
        .ok()?;
    (u64::try_from(data.len()).ok()? <= cap).then_some(data)
}

/// [`read_regular`] as text; `None` when it isn't UTF-8.
pub fn read_regular_text(path: &Path, cap: u64) -> Option<String> {
    String::from_utf8(read_regular(path, cap)?).ok()
}

/// Makes a FIFO at `path`. Only for tests of what reads files.
///
/// # Errors
///
/// When the FIFO can't be made.
#[doc(hidden)]
pub fn fifo(path: &Path) -> std::io::Result<()> {
    rustix::fs::mknodat(
        rustix::fs::CWD,
        path,
        FileType::Fifo,
        Mode::RUSR | Mode::WUSR,
        0,
    )
    .map_err(std::io::Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_regular_files_under_the_cap_are_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, b"hello").unwrap();
        assert_eq!(read_regular(&file, 5).as_deref(), Some(&b"hello"[..]));
        assert_eq!(read_regular(&file, 4), None);
        assert_eq!(read_regular(dir.path(), 100), None, "a directory");
        assert_eq!(read_regular(Path::new("/dev/zero"), 100), None, "a device");
        let pipe = dir.path().join("pipe");
        fifo(&pipe).unwrap();
        assert_eq!(read_regular(&pipe, 100), None, "a FIFO returns at once");
    }

    /// Waits `millis` for nothing: a receive that times out.
    fn pause(millis: u64) {
        let (_kept, receiver) = std::sync::mpsc::channel::<()>();
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(millis))
                .is_err()
        );
    }

    #[test]
    fn a_fifo_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        fifo(&pipe).unwrap();
        // a writer's open blocks until someone opens the read end
        let writer = {
            let pipe = pipe.clone();
            std::thread::spawn(move || std::fs::OpenOptions::new().write(true).open(pipe))
        };
        // long enough for the writer to be blocked in its open
        pause(200);
        assert_eq!(read_regular(&pipe, 100), None);
        pause(100);
        assert!(!writer.is_finished(), "read_regular opened the FIFO");
        // lets the writer go
        let reader = rustix::fs::open(&pipe, OFlags::RDONLY | OFlags::NONBLOCK, Mode::empty());
        assert!(reader.is_ok());
        assert!(writer.join().unwrap().is_ok());
    }
}
