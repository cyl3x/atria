//! When a service that lost its backend tries again: [`RetryWhen`], what
//! [`Service::retry_when`](super::Service::retry_when) returns.

use std::convert::Infallible;
use std::error::Error as StdError;
use std::future::{Future, pending};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::time::sleep;

use super::LocalBoxFuture;
use crate::{Detail, FileWatch, FileWatchError, wait_for_socket};

/// Why a wait for the backend failed: the runtime logs it and tries again after a backoff.
pub type WatchError = Box<dyn StdError>;

/// The event after which a run that ended as unavailable starts again. The runtime restarts the
/// service when it happens, so it holds at once when the backend is already back.
///
/// A wait that can't tell ([`backoff`](Self::backoff), the default) tries again at once, then
/// after 500 ms, doubling up to 30 s.
#[must_use]
pub struct RetryWhen {
    wait: Wait,
}

enum Wait {
    Backoff,
    Until(LocalBoxFuture<'static, Result<(), WatchError>>),
}

impl std::fmt::Debug for RetryWhen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.wait {
            Wait::Backoff => "RetryWhen::backoff",
            Wait::Until(_) => "RetryWhen::until",
        })
    }
}

impl RetryWhen {
    /// Nothing to wait for: the service tries again after a backoff, at once, then after 500 ms,
    /// doubling up to 30 s.
    pub const fn backoff() -> Self {
        Self {
            wait: Wait::Backoff,
        }
    }

    /// Never: the backend doesn't come back under a running shell (a socket the environment
    /// names, a directory that was made for this session).
    pub fn never() -> Self {
        Self::from_future(pending::<Result<(), Infallible>>())
    }

    /// After `delay`, for a backend whose absence leaves no event to wait for.
    pub fn after(delay: Duration) -> Self {
        Self::from_future(async move {
            sleep(delay).await;
            Ok::<(), Infallible>(())
        })
    }

    /// Once something listens at the socket `path`. A directory that is missing never comes back;
    /// `from_future(wait_for_socket(path))` ends in an error there instead, which retries after a
    /// backoff.
    pub fn socket(path: impl Into<PathBuf>) -> Self {
        Self::sockets([path.into()])
    }

    /// Once something listens at each socket, in order: either may be the one that is missing.
    /// A directory that is missing never comes back.
    pub fn sockets(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let paths: Vec<PathBuf> = paths.into_iter().collect();
        Self::from_future(async move {
            for path in &paths {
                match wait_for_socket(path).await {
                    Ok(()) => {}
                    Err(FileWatchError::Missing { .. }) => return pending().await,
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        })
    }

    /// Once the directory `path` exists.
    pub fn directory(path: impl Into<PathBuf>) -> Self {
        let path: PathBuf = path.into();
        Self::from_future(async move { wait_for_directory(&path).await })
    }

    /// Once `check` holds, asked at once and after each change in `directories`; one that doesn't
    /// exist is watched through its nearest parent that does. Never, while none can be watched.
    pub fn usable(
        directories: impl IntoIterator<Item = PathBuf>,
        check: impl Fn() -> Result<(), String> + 'static,
    ) -> Self {
        let directories: Vec<PathBuf> = directories.into_iter().collect();
        Self::from_future(async move { until_usable(&directories, check).await })
    }

    /// When `wait` resolves, for a backend the other constructors don't cover. A failure is logged
    /// and the service tries again after a backoff.
    pub fn from_future<E: StdError + 'static>(
        wait: impl Future<Output = Result<(), E>> + 'static,
    ) -> Self {
        Self {
            wait: Wait::Until(Box::pin(async move {
                wait.await.map_err(|error| Box::new(error) as WatchError)
            })),
        }
    }

    /// The wait, or `None` for [`backoff`](Self::backoff).
    #[doc(hidden)]
    pub fn into_wait(self) -> Option<LocalBoxFuture<'static, Result<(), WatchError>>> {
        match self.wait {
            Wait::Backoff => None,
            Wait::Until(wait) => Some(wait),
        }
    }
}

async fn wait_for_directory(directory: &Path) -> Result<(), FileWatchError> {
    let mut watch = FileWatch::new()?;
    watch.add_name(directory, Detail::Names)?;
    // checked after the watch is placed, so a directory created in between isn't missed
    if directory.is_dir() {
        return Ok(());
    }
    watch.changed().await
}

async fn until_usable(
    directories: &[PathBuf],
    usable: impl Fn() -> Result<(), String>,
) -> Result<(), FileWatchError> {
    loop {
        let mut watch = FileWatch::new()?;
        let mut watching = false;
        for directory in directories {
            watching |= watch
                .add_entries(directory, Detail::Attributes)
                .or_else(|_| watch.add_name(directory, Detail::Attributes))
                .is_ok();
        }
        // checked after the watches are placed, so a file created in between isn't missed
        if usable().is_ok() {
            return Ok(());
        }
        if !watching {
            return pending().await;
        }
        match watch.changed().await {
            // a directory that went away is a reason to look again, like any other change
            Ok(()) | Err(FileWatchError::Ended { .. }) => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::{sleep, timeout};

    use super::*;

    thread_local! {
        /// The listeners the tests keep until the thread ends.
        static KEPT: std::cell::RefCell<Vec<std::os::unix::net::UnixListener>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    const SOON: Duration = Duration::from_millis(200);
    const PATIENCE: Duration = Duration::from_secs(5);

    async fn resolves(retry: RetryWhen) -> bool {
        let Some(wait) = retry.into_wait() else {
            return false;
        };
        timeout(SOON, wait).await.is_ok_and(|result| result.is_ok())
    }

    async fn resolves_after(retry: RetryWhen, then: impl FnOnce()) {
        let wait = retry.into_wait().unwrap();
        let waiting = tokio::task::spawn_local(wait);
        sleep(SOON).await;
        assert!(!waiting.is_finished(), "resolved before its backend came");
        then();
        timeout(PATIENCE, waiting).await.unwrap().unwrap().unwrap();
    }

    async fn local<F: Future>(test: F) -> F::Output {
        tokio::task::LocalSet::new().run_until(test).await
    }

    #[tokio::test]
    async fn backoff_has_nothing_to_wait_for_and_never_does_not_resolve() {
        assert!(RetryWhen::backoff().into_wait().is_none());
        assert!(!resolves(RetryWhen::never()).await);
    }

    #[tokio::test(start_paused = true)]
    async fn after_resolves_once_the_time_has_passed() {
        let wait = RetryWhen::after(Duration::from_secs(5))
            .into_wait()
            .unwrap();
        let mut wait = std::pin::pin!(wait);
        assert!(
            timeout(Duration::from_secs(4), wait.as_mut())
                .await
                .is_err()
        );
        timeout(Duration::from_secs(2), wait)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_future_resolves_with_its_own_result_and_a_failure_is_an_error() {
        assert!(
            resolves(RetryWhen::from_future(async {
                Ok::<(), std::io::Error>(())
            }))
            .await
        );
        let failing = RetryWhen::from_future(async { Err(std::io::Error::other("no")) });
        let result = failing.into_wait().unwrap().await;
        assert_eq!(result.unwrap_err().to_string(), "no");
    }

    #[tokio::test]
    async fn a_socket_resolves_when_something_listens() {
        local(async {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("sock");
            let held = path.clone();
            resolves_after(RetryWhen::socket(path), move || {
                KEPT.with(|kept| {
                    kept.borrow_mut()
                        .push(std::os::unix::net::UnixListener::bind(held).unwrap());
                });
            })
            .await;
        })
        .await;
    }

    #[tokio::test]
    async fn sockets_wait_for_each_and_a_missing_directory_never_comes_back() {
        local(async {
            let root = tempfile::tempdir().unwrap();
            let (first, second) = (root.path().join("a"), root.path().join("b"));
            let listening = std::os::unix::net::UnixListener::bind(&first).unwrap();
            let held = second.clone();
            resolves_after(RetryWhen::sockets([first, second]), move || {
                KEPT.with(|kept| {
                    kept.borrow_mut()
                        .push(std::os::unix::net::UnixListener::bind(held).unwrap());
                });
            })
            .await;
            drop(listening);
            let missing = root.path().join("gone/sock");
            assert!(!resolves(RetryWhen::sockets([missing])).await);
        })
        .await;
    }

    #[tokio::test]
    async fn a_directory_resolves_when_it_exists() {
        local(async {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("input");
            let made = path.clone();
            resolves_after(RetryWhen::directory(path), move || {
                std::fs::create_dir(made).unwrap();
            })
            .await;
            assert!(resolves(RetryWhen::directory(root.path())).await);
        })
        .await;
    }

    #[tokio::test]
    async fn usable_resolves_once_the_check_holds_through_a_missing_directory() {
        local(async {
            let root = tempfile::tempdir().unwrap();
            let directory = root.path().join("helpers");
            let file = directory.join("helper");
            let (check, made) = (file.clone(), directory.clone());
            let retry = RetryWhen::usable([directory], move || {
                check
                    .is_file()
                    .then_some(())
                    .ok_or_else(|| "no file".to_owned())
            });
            let waiting = tokio::task::spawn_local(retry.into_wait().unwrap());
            sleep(SOON).await;
            assert!(!waiting.is_finished(), "resolved before its backend came");
            // the directory first: watched anew, and still not usable
            std::fs::create_dir(&made).unwrap();
            sleep(SOON).await;
            assert!(!waiting.is_finished(), "resolved with only the directory");
            std::fs::write(&file, "").unwrap();
            timeout(PATIENCE, waiting).await.unwrap().unwrap().unwrap();
            assert!(resolves(RetryWhen::usable([made], || Ok(()))).await);
        })
        .await;
    }

    #[tokio::test]
    async fn usable_never_resolves_while_nothing_can_be_watched() {
        let retry = RetryWhen::usable([PathBuf::from("/nonexistent/atria/none")], || {
            Err("no".to_owned())
        });
        assert!(!resolves(retry).await);
    }
}
