//! A compositor with no globals, for the tests of what needs a connection and nothing on it.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::event::{PollFd, PollFlags, poll};

/// A compositor with no globals, on a socket of its own: enough for a connection to be made,
/// and for capture to be unsupported.
pub(crate) struct EmptyCompositor {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    pub(crate) socket: PathBuf,
    _directory: tempfile::TempDir,
}

struct Nobody;

impl wayland_server::backend::ClientData for Nobody {}

struct Empty;

impl EmptyCompositor {
    pub(crate) fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("empty-0");
        let listener = wayland_server::ListeningSocket::bind_absolute(socket.clone()).unwrap();
        let mut display = wayland_server::Display::<Empty>::new().unwrap();
        let mut handle = display.handle();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let stop = Arc::clone(&stop);
            move || {
                while !stop.load(Ordering::Relaxed) {
                    while let Some(stream) = listener.accept().unwrap() {
                        handle.insert_client(stream, Arc::new(Nobody)).unwrap();
                    }
                    display.dispatch_clients(&mut Empty).unwrap();
                    display.flush_clients().unwrap();
                    let backend = display.backend();
                    let fds = backend.poll_fd();
                    let mut polled = [
                        PollFd::new(&fds, PollFlags::IN),
                        PollFd::new(&listener, PollFlags::IN),
                    ];
                    let tick = rustix::event::Timespec {
                        tv_sec: 0,
                        tv_nsec: 20_000_000,
                    };
                    poll(&mut polled, Some(&tick)).unwrap();
                }
            }
        });
        Self {
            stop,
            thread: Some(thread),
            socket,
            _directory: directory,
        }
    }
}

impl Drop for EmptyCompositor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap_or_default();
        }
    }
}

impl
    wayland_server::Dispatch<
        wayland_server::protocol::wl_registry::WlRegistry,
        wayland_server::protocol::wl_registry::WlRegistry,
    > for Empty
{
    fn request(
        _: &mut Self,
        _: &wayland_server::Client,
        _: &wayland_server::protocol::wl_registry::WlRegistry,
        _: wayland_server::protocol::wl_registry::Request,
        _: &wayland_server::protocol::wl_registry::WlRegistry,
        _: &wayland_server::DisplayHandle,
        _: &mut wayland_server::DataInit<'_, Self>,
    ) {
    }
}
