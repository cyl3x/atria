//! The IPC protocol and its blocking client, without the UI stack.
//!
//! It holds the wire types ([`Request`], [`Response`]), the [`Stats`] a shell answers with, the
//! socket's path ([`Endpoint`]) and the client ([`send`]). The server and the lock that keeps one
//! instance per display belong to `atria-framework`, and what a request does to `atria`.
//!
//! The protocol is JSON lines: a client writes one [`Request`] per line and reads one
//! [`Response`] line for each, in order, on a connection it keeps as long as it likes. A line
//! that isn't a request gets an error. docs/architecture.md, "IPC", has an example exchange. One
//! instance runs per Wayland display and listens on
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
    Anchors, Cache, CompiledSize, Config, Frames, Gpu, Heap, Helper, HelperKind, Margins, Mark,
    Memory, Part, Placement, PointerAt, Process, Service, Stats, Task, ThreadCpu, Why, WhyWindow,
    WindowStats, WorkItem,
};
