//! Where the instance on a Wayland display listens.

use std::ffi::OsString;
use std::path::PathBuf;

use atria_core::runtime_dir;

/// The directory of the instance on one Wayland display:
/// `$XDG_RUNTIME_DIR/atria/<display>/`, holding `ipc.sock` and `ipc.lock`. In the path, every
/// byte of the display but ASCII letters, digits, `-` and `_` is percent-encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// The display's name as `WAYLAND_DISPLAY` gives it, for messages.
    pub display: String,
    dir: PathBuf,
}

impl Endpoint {
    /// The endpoint for the display in `WAYLAND_DISPLAY`, the one this process connects to.
    ///
    /// `None` when `XDG_RUNTIME_DIR` isn't set to an absolute path.
    pub fn from_env() -> Option<Self> {
        Self::new(
            std::env::var_os("XDG_RUNTIME_DIR"),
            std::env::var_os("WAYLAND_DISPLAY"),
        )
    }

    /// The endpoint for `display` (`WAYLAND_DISPLAY`) under `runtime_dir` (`XDG_RUNTIME_DIR`).
    /// An unset or empty display is `wayland-0`, as for libwayland. `None` when `runtime_dir`
    /// isn't an absolute path.
    pub fn new(runtime_dir: Option<OsString>, display: Option<OsString>) -> Option<Self> {
        let dir = runtime_dir::display_dir(runtime_dir, display.clone())?;
        Some(Self {
            dir,
            display: runtime_dir::display_name(display)
                .to_string_lossy()
                .into_owned(),
        })
    }

    /// The directory itself.
    pub fn dir(&self) -> &std::path::Path {
        &self.dir
    }

    /// The socket the instance listens on.
    pub fn socket(&self) -> PathBuf {
        self.dir.join("ipc.sock")
    }

    /// The lock file, holding the instance's process id.
    pub fn lock(&self) -> PathBuf {
        self.dir.join("ipc.lock")
    }
}
