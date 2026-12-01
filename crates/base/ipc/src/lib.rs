//! The shell's IPC protocol and its client, free of the UI stack: the wire types ([`Request`],
//! [`Response`] and what they carry), the [`Stats`] a shell answers with, the socket's path
//! ([`Endpoint`]) and the blocking client ([`send`]). It doesn't own the server or the lock that
//! keep one instance per display (`atria-framework`), nor what a request does (`atria`).
//!
//! The protocol is JSON lines: a client writes one [`Request`] per line and reads one
//! [`Response`] line for each, in order, on a connection it keeps as long as it likes. Every line
//! gets a response, so a line that isn't a request gets an error. docs/architecture.md, "IPC", has
//! an example exchange. One instance runs per Wayland display and listens on
//! `$XDG_RUNTIME_DIR/atria/<WAYLAND_DISPLAY>/ipc.sock`.

mod client;
mod endpoint;
mod error;
mod protocol;
mod stats;

pub use client::{exchange, runtime_dir, send, send_waiting};
pub use endpoint::Endpoint;
pub use error::Error;
pub use protocol::{
    Element, ErrorCode, Handler, Instances, Listing, MAX_LINE, PROTOCOL, Parameter, Refusal,
    Request, Response, Selector, SurfaceRole, TestEvent, TestEvents, Tree, TreeNode, TreeWindow,
    Window,
};
pub use stats::{
    Anchors, Cache, CompiledSize, Config, Frames, Gpu, Heap, Margins, Mark, Memory, Part,
    Placement, PointerAt, Process, Service, Stats, Task, ThreadCpu, Why, WhyWindow, WindowStats,
    WorkItem,
};
