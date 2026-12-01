//! The crate's error type.

use khronos_egl as egl;
use smithay_client_toolkit::reexports::calloop;
use wayland_client::{
    ConnectError, DispatchError,
    globals::{BindError, GlobalError},
};

/// What can go wrong setting up or running the Wayland platform.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// `WAYLAND_DISPLAY` names no compositor, or the connection failed.
    #[error("connecting to the Wayland compositor")]
    Connect(#[source] ConnectError),
    /// The registry couldn't be read.
    #[error("reading the compositor's globals")]
    Globals(#[source] GlobalError),
    /// A required protocol is missing or has an unsupported version.
    #[error("binding {interface}")]
    Bind {
        /// The protocol interface, such as `zwlr_layer_shell_v1`.
        interface: &'static str,
        /// What the binding reported.
        #[source]
        source: BindError,
    },
    /// Talking to the compositor failed while setting up.
    #[error("waiting for the compositor's initial state")]
    Roundtrip(#[source] DispatchError),
    /// An EGL call failed.
    #[error("{call}")]
    Egl {
        /// The EGL function, such as `eglInitialize`.
        call: &'static str,
        /// The EGL error code.
        #[source]
        source: egl::Error,
    },
    /// The display offers no config the renderer can use.
    #[error("no EGL config with 8-bit RGBA, a stencil buffer and OpenGL ES 3")]
    NoEglConfig,
    /// The EGL window for a Wayland surface couldn't be created.
    #[error("creating the EGL window of a surface")]
    EglWindow(#[source] wayland_egl::Error),
    /// A `wl_shm` buffer couldn't be made: a window's with the software renderer, or a reveal
    /// strip's.
    #[error("creating a window's shared-memory buffers")]
    Shm(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The event loop couldn't be set up or dispatched; at runtime this means the compositor is
    /// gone.
    #[error("running the event loop")]
    EventLoop(#[source] calloop::Error),
    /// [`run_event_loop`](slint::platform::Platform::run_event_loop) was called while it already
    /// runs.
    #[error("the event loop is already running")]
    AlreadyRunning,
    /// The compositor can't lock the session: it lacks `ext_session_lock_manager_v1`.
    #[error("the compositor can't lock the session")]
    LockUnsupported,
    /// A lock was asked for, but no window is a lock window and the config has no kind of lock
    /// window, so nothing could unlock it again.
    #[error("no window is a lock window")]
    NoLockWindow,
    /// A window was asked to be a toplevel, but the compositor lacks `xdg_wm_base`.
    #[error("the compositor has no xdg_wm_base for toplevel windows")]
    ToplevelUnsupported,
    /// A window that this platform didn't create.
    #[error("the window doesn't belong to this platform")]
    UnknownWindow,
}

impl Error {
    pub(crate) fn shm(source: impl std::error::Error + Send + Sync + 'static) -> Self {
        Self::Shm(Box::new(source))
    }

    pub(crate) fn egl(call: &'static str) -> impl FnOnce(egl::Error) -> Self {
        move |source| Self::Egl { call, source }
    }
}
