//! The IPC socket's server, through which `atria msg` and other clients reach the running shell.
//! It owns the socket's listener and the lock on `ipc.lock` next to it, a file with the process
//! id; the protocol, the socket's path and the client are `atria-ipc`'s, and what a request does
//! is the runtime's, on the UI thread.
//!
//! One instance runs per Wayland display. [`start`] serves the socket on the services runtime and
//! hands each request to the UI thread as an [`Incoming`].

mod claim;
mod server;

pub use server::{Gone, Incoming, Pending, Reply, start};
