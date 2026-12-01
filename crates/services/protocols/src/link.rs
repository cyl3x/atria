//! The connection to the compositor and its read loop, for services that keep a Wayland connection
//! of their own on the services runtime: the event queue is read through an async descriptor, with
//! no thread. The descriptor is registered with the runtime [`Link::connect`] runs on.
//!
//! libwayland's `read_events` reports a socket with nothing in it as success, so the read asks
//! the socket (`poll`, zero timeout) and returns `WouldBlock` when it is empty; otherwise the
//! descriptor stays ready and the loop spins at 100 % of a core. Dispatch before flushing,
//! because dispatching queues requests and nothing wakes the loop to send them later.

use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::task::{Context, Poll};

use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::net::UnixStream;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::{Connection, Dispatch, EventQueue};

use crate::Error;

/// A connection and the descriptor the reactor polls for it.
#[derive(Debug)]
pub struct Link {
    conn: Connection,
    socket: AsyncFd<OwnedFd>,
}

impl Link {
    /// Connects to the compositor at `socket` and reads its globals; the round trip runs on the
    /// blocking pool, since it waits for the compositor.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] when the socket can't be connected to or the globals can't be read.
    pub async fn connect<D>(socket: &Path) -> Result<(Self, GlobalList, EventQueue<D>), Error>
    where
        D: Dispatch<WlRegistry, GlobalListContents> + 'static,
    {
        let stream = UnixStream::connect(socket).await.map_err(connect_error)?;
        let stream = stream.into_std().map_err(connect_error)?;
        let conn = Connection::from_socket(stream).map_err(connect_error)?;
        let (globals, queue) = atria_core::spawn_blocking({
            let conn = conn.clone();
            move || registry_queue_init::<D>(&conn)
        })
        .await
        .map_err(connect_error)?
        .map_err(connect_error)?;
        // a duplicate, so that the reactor owns what it polls
        let poll = conn
            .backend()
            .poll_fd()
            .try_clone_to_owned()
            .map_err(connect_error)?;
        #[expect(
            deprecated,
            reason = "its replacement is unsafe, which this crate denies; the condition it states \
                      holds: the duplicate stays open and the same until the AsyncFd is dropped"
        )]
        let socket = AsyncFd::with_interest(poll, Interest::READABLE).map_err(connect_error)?;
        Ok((Self { conn, socket }, globals, queue))
    }

    /// The connection, to bind on and to build proxies from.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Reads what the compositor has sent into the queue; `Pending` registers the waker with the
    /// socket. `Ready` follows a read, or events already queued. Handle them with
    /// `dispatch_pending` on the queue, then [`flush`](Self::flush).
    ///
    /// # Errors
    ///
    /// [`Error::Connection`] when the connection is broken or the compositor broke the protocol.
    pub fn poll_read(&self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        loop {
            let mut ready = match self.socket.poll_read_ready(cx) {
                Poll::Ready(Ok(ready)) => ready,
                Poll::Ready(Err(error)) => return Poll::Ready(Err(connection_error(error))),
                Poll::Pending => return Poll::Pending,
            };
            let read = ready.try_io(|fd| match self.conn.prepare_read() {
                // events are queued already: nothing to read until they are handled
                None => Ok(()),
                Some(guard) if !readable(fd.get_ref()) => {
                    drop(guard);
                    Err(io::ErrorKind::WouldBlock.into())
                }
                Some(guard) => match guard.read() {
                    Ok(_) => Ok(()),
                    Err(WaylandError::Io(error)) => Err(error),
                    Err(error) => Err(io::Error::other(error)),
                },
            });
            if let Ok(read) = read {
                return Poll::Ready(read.map_err(connection_error));
            }
        }
    }

    /// Sends what is queued. A full socket buffer isn't waited for: the rest goes with the next
    /// flush.
    ///
    /// # Errors
    ///
    /// [`Error::Connection`] when the connection is broken.
    pub fn flush(&self) -> Result<(), Error> {
        match self.conn.flush() {
            Ok(()) => Ok(()),
            Err(WaylandError::Io(error)) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(error) => Err(connection_error(error)),
        }
    }
}

/// Whether the socket has something to read now.
fn readable(fd: &OwnedFd) -> bool {
    let mut polled = [rustix::event::PollFd::new(fd, rustix::event::PollFlags::IN)];
    let now = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // an error leaves it to the read, which reports it
    rustix::event::poll(&mut polled, Some(&now)).map_or(true, |ready| ready > 0)
}

pub(crate) fn connect_error(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Connect {
        source: Box::new(error),
    }
}

pub(crate) fn connection_error(error: impl std::error::Error + Send + Sync + 'static) -> Error {
    Error::Connection {
        source: Box::new(error),
    }
}
