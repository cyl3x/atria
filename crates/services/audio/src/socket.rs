//! PipeWire's socket: where libpipewire's clients look for it, and waiting for it to return.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use atria_core::{Detail, FileWatch};
use tokio::net::UnixStream;

use crate::Error;

const DEFAULT_REMOTE: &str = "pipewire-0";

/// The socket libpipewire's clients connect to with the environment `var` reads:
/// `$PIPEWIRE_REMOTE` when it's absolute, else it or `pipewire-0` in `$PIPEWIRE_RUNTIME_DIR` or
/// `$XDG_RUNTIME_DIR`. `None` without a runtime directory. A list of remotes in
/// `$PIPEWIRE_REMOTE` isn't supported.
pub(crate) fn from_env(var: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let set = |name| var(name).filter(|value| !value.is_empty());
    let remote = set("PIPEWIRE_REMOTE");
    if let Some(remote) = &remote
        && Path::new(remote).is_absolute()
    {
        return Some(PathBuf::from(remote));
    }
    let directory = set("PIPEWIRE_RUNTIME_DIR").or_else(|| set("XDG_RUNTIME_DIR"))?;
    Some(PathBuf::from(directory).join(remote.unwrap_or_else(|| DEFAULT_REMOTE.into())))
}

/// Resolves once PipeWire's socket at `path` takes connections, or once a socket is created at
/// `path`, whichever comes first.
///
/// A socket file left behind by a killed PipeWire refuses connections, so its existence alone
/// isn't enough: that would restart the service in a loop.
pub(crate) async fn wait_for_socket(path: &Path) -> Result<(), Error> {
    let watch_error = |source| Error::Watch {
        path: path.to_owned(),
        source,
    };
    let mut watch = FileWatch::new().map_err(watch_error)?;
    watch.add_name(path, Detail::Names).map_err(watch_error)?;
    // checked after the watch is placed, so a socket created in between isn't missed
    if UnixStream::connect(path).await.is_ok() {
        return Ok(());
    }
    watch.changed().await.map_err(watch_error)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use tempfile::TempDir;
    use tokio::net::UnixListener;
    use tokio::time::timeout;

    use super::*;

    const A_WHILE: Duration = Duration::from_secs(5);

    fn env(vars: &[(&str, &str)]) -> Option<PathBuf> {
        let vars: HashMap<&str, &str> = vars.iter().copied().collect();
        from_env(|name| vars.get(name).map(OsString::from))
    }

    #[test]
    fn the_socket_is_found_as_libpipewire_finds_it() {
        assert_eq!(
            env(&[("XDG_RUNTIME_DIR", "/run/user/1000")]),
            Some(PathBuf::from("/run/user/1000/pipewire-0"))
        );
        assert_eq!(
            env(&[
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("PIPEWIRE_RUNTIME_DIR", "/tmp/pw"),
                ("PIPEWIRE_REMOTE", "pipewire-1"),
            ]),
            Some(PathBuf::from("/tmp/pw/pipewire-1"))
        );
        assert_eq!(
            env(&[
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("PIPEWIRE_REMOTE", "/elsewhere/socket"),
            ]),
            Some(PathBuf::from("/elsewhere/socket"))
        );
        assert_eq!(
            env(&[
                ("XDG_RUNTIME_DIR", "/run/user/1000"),
                ("PIPEWIRE_REMOTE", "")
            ]),
            Some(PathBuf::from("/run/user/1000/pipewire-0"))
        );
        assert_eq!(env(&[("PIPEWIRE_REMOTE", "pipewire-0")]), None);
        assert_eq!(env(&[]), None);
    }

    #[tokio::test]
    async fn waiting_ends_at_once_when_the_socket_takes_connections() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("pipewire-0");
        let _listener = UnixListener::bind(&path).unwrap();
        timeout(A_WHILE, wait_for_socket(&path))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_socket_left_behind_is_waited_out_until_it_is_replaced() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("pipewire-0");
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        let mut waiting = Box::pin(wait_for_socket(&path));
        assert!(
            timeout(Duration::from_millis(100), &mut waiting)
                .await
                .is_err()
        );

        // PipeWire takes its lock file before it binds the socket
        std::fs::write(dir.path().join("pipewire-0.lock"), "").unwrap();
        assert!(
            timeout(Duration::from_millis(100), &mut waiting)
                .await
                .is_err()
        );

        std::fs::remove_file(&path).unwrap();
        let _listener = UnixListener::bind(&path).unwrap();
        timeout(A_WHILE, waiting).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_directory_that_is_missing_cant_be_watched() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("gone").join("pipewire-0");
        assert!(matches!(
            wait_for_socket(&path).await,
            Err(Error::Watch { .. })
        ));
    }
}
