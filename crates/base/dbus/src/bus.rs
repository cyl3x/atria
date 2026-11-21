use std::io;
use std::time::Duration;

use serde::Serialize;
use tokio::time::timeout;
use zbus::proxy::MethodFlags;
use zbus::zvariant::{DynamicDeserialize, DynamicType};
use zbus::{Connection, ObjectPath};

use crate::Error;
use crate::error::no_answer;

/// How long the bus gets to answer: zbus waits forever by default, and a hung call holds up a
/// service's run. A connection that also serves objects sets it with `method_timeout` as well.
pub const METHOD_TIMEOUT: Duration = Duration::from_secs(5);

/// `call`, or [`timed_out`](crate::timed_out) once [`METHOD_TIMEOUT`] has passed without an answer.
///
/// For what the connection's own method timeout doesn't bound: a future of several calls. A single
/// call on a connection from [`Bus::connect`] or [`Bus::serving`] needs no wrapper, and a call
/// with flags goes through [`call_no_autostart`], which zbus leaves out of the timeout.
///
/// # Errors
///
/// What `call` fails with, or the timeout.
pub async fn answered<T>(call: impl Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    timeout(METHOD_TIMEOUT, call)
        .await
        .unwrap_or_else(|_elapsed| Err(no_answer()))
}

/// Calls `method` of `interface` on the object at `path` of `destination`, with `NO_AUTO_START`
/// (a shell must not start a service the user stopped), and gives up after [`METHOD_TIMEOUT`].
///
/// zbus leaves a call with flags out of the connection's method timeout, so a call made with
/// `#[zbus(no_autostart)]` waits for ever on a service that never answers; this is the one way
/// to make such a call.
///
/// # Errors
///
/// What the call fails with, or the timeout.
pub async fn call_no_autostart<B, R>(
    connection: &Connection,
    destination: &str,
    path: &ObjectPath<'_>,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<R>
where
    B: Serialize + DynamicType,
    R: for<'d> DynamicDeserialize<'d>,
{
    answered(async {
        zbus::Proxy::new(connection, destination, path, interface)
            .await?
            .call_with_flags(method, MethodFlags::NO_AUTO_START, body)
            .await?
            .ok_or(zbus::Error::InvalidReply)
    })
    .await
}

/// A connection to a bus. Cloning shares the connection.
#[derive(Debug, Clone)]
pub struct Bus {
    connection: Connection,
}

impl Bus {
    /// Connects to the bus at `address`, giving up after five seconds; method calls on the
    /// connection give up after that too.
    ///
    /// # Errors
    ///
    /// [`Error::Connect`] when the bus can't be reached, refuses the connection, or is too slow.
    pub async fn connect(address: &str) -> Result<Self, Error> {
        let connecting = Self::serving(address).build();
        let connection = timeout(METHOD_TIMEOUT, connecting)
            .await
            .unwrap_or_else(|_elapsed| Err(io::Error::from(io::ErrorKind::TimedOut).into()))
            .map_err(|source| Error::Connect {
                address: address.to_owned(),
                source: Box::new(source),
            })?;
        Ok(Self { connection })
    }

    /// The builder of a connection to the bus at `address` with the method timeout set, for one
    /// that also serves objects (`serve_at`) and is then wrapped with
    /// [`from_connection`](Self::from_connection).
    pub fn serving(address: &str) -> zbus::connection::Builder<'_> {
        zbus::connection::Builder::address(address).method_timeout(METHOD_TIMEOUT)
    }

    /// Wraps a connection made elsewhere, such as one that also serves objects.
    pub fn from_connection(connection: Connection) -> Self {
        Self { connection }
    }

    /// The connection, for building proxies and making calls on.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timed_out;

    #[tokio::test(start_paused = true)]
    async fn a_call_that_never_answers_runs_out_as_a_timeout() {
        let error = answered(std::future::pending::<zbus::Result<()>>())
            .await
            .unwrap_err();
        assert!(timed_out(&error));
        assert_eq!(answered(async { Ok(3) }).await.unwrap(), 3);
    }
}
