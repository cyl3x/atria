//! The services thread: one current-thread tokio runtime for everything asynchronous, with a
//! `LocalSet` the actors run on. Never a multi-threaded runtime: the services share one thread,
//! and only blocking jobs go to the runtime's blocking pool.

use std::fmt;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::LocalSet;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{error, warn};

use super::Actor;
use super::supervise::{Spawned, launch};
use crate::Error;
use crate::definition::Attempts;

/// How long the actors get to stop, all at once: each gets 1 s for its work, and a blocking job
/// that runs longer is cut off with the runtime.
const SHUTDOWN: Duration = Duration::from_secs(2);

/// How long the runtime's blocking jobs get to end once it stops.
const BLOCKING_JOBS_GRACE: Duration = Duration::from_secs(3);

/// What the UI thread hands the services thread to run inside its `LocalSet`.
type LocalJob = Box<dyn FnOnce() + Send>;

/// The running services thread. Stop it with [`stop`](Self::stop); dropping it stops nothing.
#[derive(Debug)]
pub struct ServicesThread {
    services: Services,
    end: CancellationToken,
    thread: JoinHandle<()>,
}

/// Starts actors on the services thread, from any thread. Cheap to clone.
#[derive(Clone)]
pub struct Services {
    runtime: Handle,
    jobs: mpsc::UnboundedSender<LocalJob>,
    actors: CancellationToken,
    tracker: TaskTracker,
}

impl fmt::Debug for Services {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Services")
            .field("actors", &self.tracker.len())
            .finish_non_exhaustive()
    }
}

impl ServicesThread {
    /// Starts the thread, its runtime and its `LocalSet`.
    ///
    /// # Errors
    ///
    /// [`Error::ServicesThread`] when the thread or its runtime can't be started.
    pub fn start() -> Result<Self, Error> {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let (jobs, mut waiting) = mpsc::unbounded_channel::<LocalJob>();
        let end = CancellationToken::new();
        let quit = end.clone();
        let thread = std::thread::Builder::new()
            .name("services".into())
            .spawn(move || {
                crate::wall_sleep::mark_runtime_never_paused();
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    // longer than the 3 s sampling intervals: a shorter keep-alive would start a
                    // thread for every periodic sample, costing more than the sample
                    .max_blocking_threads(4)
                    .thread_keep_alive(Duration::from_secs(10))
                    .thread_name("services-blocking")
                    .on_thread_stop(crate::metrics::blocking_thread_ended)
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        if let Err(unsent) = sender.send(Err(error)) {
                            error!(?unsent, "the services runtime failed after start gave up");
                        }
                        return;
                    }
                };
                if sender.send(Ok(runtime.handle().clone())).is_ok() {
                    // actors run on this LocalSet: what they hold needn't be Send
                    let actors = LocalSet::new();
                    actors.block_on(&runtime, async move {
                        loop {
                            tokio::select! {
                                () = quit.cancelled() => break,
                                job = waiting.recv() => match job {
                                    Some(job) => job(),
                                    None => break,
                                },
                            }
                        }
                    });
                }
                // dropping a runtime waits without limit for its blocking jobs
                runtime.shutdown_timeout(BLOCKING_JOBS_GRACE);
            })
            .map_err(Error::ServicesThread)?;
        let runtime = receiver
            .recv()
            .map_err(|_gone| {
                Error::ServicesThread(std::io::Error::other(
                    "the services thread ended while starting",
                ))
            })?
            .map_err(Error::ServicesThread)?;
        Ok(Self {
            services: Services {
                runtime,
                jobs,
                actors: CancellationToken::new(),
                tracker: TaskTracker::new(),
            },
            end,
            thread,
        })
    }

    /// What starts actors on this thread.
    #[must_use]
    pub fn services(&self) -> Services {
        self.services.clone()
    }

    /// The services runtime, for tasks that aren't actors.
    pub fn runtime(&self) -> &Handle {
        &self.services.runtime
    }

    /// Stops every actor, each in the time its supervision allows, waiting up to 2 s for them all;
    /// then ends the thread, giving the runtime's blocking jobs up to 3 s more. Blocks the
    /// calling thread until the thread has ended: for the end of the process.
    pub fn stop(self) {
        let services = self.services;
        services.actors.cancel();
        services.tracker.close();
        let (done, stopped) = std::sync::mpsc::channel();
        let tracker = services.tracker.clone();
        services.runtime.spawn(async move {
            tracker.wait().await;
            // the receiver is gone only if it stopped waiting
            let _gone = done.send(());
        });
        if stopped.recv_timeout(SHUTDOWN).is_err() {
            warn!("services still stopping, ending them");
        }
        self.end.cancel();
        if self.thread.join().is_err() {
            error!("the services thread panicked");
        }
    }
}

impl Services {
    /// Starts actor `S` for `config` on the services thread's `LocalSet`, and returns its ends.
    /// It runs until its handle stops it or the thread stops; an actor started after the thread
    /// began to stop never runs and reports itself stopped.
    ///
    /// # Errors
    ///
    /// [`Error::ServicesGone`] when the thread has ended.
    pub fn spawn<S: Actor>(&self, config: S::Config) -> Result<Spawned<S>, Error> {
        self.spawn_with(config, Attempts::new(S::WAIT, Arc::new(|| {})))
    }

    /// Like [`spawn`](Self::spawn), with the table of attempts the caller reads: the windows'
    /// calls begin their attempts in it, and it tells the caller when a watched one changed.
    ///
    /// # Errors
    ///
    /// [`Error::ServicesGone`] when the thread has ended.
    pub fn spawn_with<S: Actor>(
        &self,
        config: S::Config,
        attempts: Arc<Attempts>,
    ) -> Result<Spawned<S>, Error> {
        let (start, spawned) = launch::<S>(config, self.actors.child_token(), attempts);
        let tracker = self.tracker.clone();
        self.jobs
            .send(Box::new(move || {
                // the tracker, not the handle, is what the stop waits for
                drop(tokio::task::spawn_local(tracker.track_future(start())));
            }))
            .map_err(|_gone| Error::ServicesGone)?;
        Ok(spawned)
    }

    /// The services runtime, for tasks that aren't actors.
    pub fn runtime(&self) -> &Handle {
        &self.runtime
    }
}
