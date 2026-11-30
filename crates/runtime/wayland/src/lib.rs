//! The Slint platform on Wayland: every Slint window is a layer surface (or an `xdg_toplevel`, a
//! window of the compositor's, when it asks), rendered with Slint's
//! software renderer into `wl_shm` buffers, which loads no Mesa (or, with `ATRIA_RENDERER=gpu`,
//! with `FemtoVG` through one shared EGL context), scaled fractionally where the compositor
//! supports it, with input (pointer, keyboard, touch), popups and toplevels, the session lock,
//! the clipboard and drag and drop; and the event loop the UI thread runs.
//!
//! It owns the Wayland connection and everything on it. It doesn't know what a window shows or
//! when: that's the framework's (`atria-framework`). Compositor state such as windows and
//! workspaces comes from the compositor's service, not from here.
//!
//! Background: docs/development/wayland-platform.md.

#![expect(
    unsafe_code,
    reason = "EGL takes raw pointers to Wayland objects; the shm canvas is reinterpreted as pixels"
)]

mod blur;
mod clipboard;
mod clock;
mod cursor;
mod drag;
mod drag_icon;
mod egl;
mod error;
mod first_keymap;
mod frames;
mod gpu_memory;
mod keys;
mod layer;
mod platform;
mod popup;
mod power;
mod presentation;
mod repeat;
mod scale;
mod shm;
mod state;
mod strip;
mod toplevel;
mod touch;
mod touch_typing;
mod transfer;
mod window;

pub use blur::{BlurRegion, MAX_RADIUS};
pub use error::Error;
pub use frames::FrameStats;
pub use gpu_memory::{GpuMemory, gpu_memory};
pub use keys::{KeyAction, KeyModifiers};
pub use layer::{
    Anchor, Edge, ExclusiveZone, KeyboardInteractivity, Layer, LayerConfig, Margins, Rect,
};
pub use platform::{
    Handle, KeyLocks, LockScreen, LockState, Output, WaylandPlatform, gpu_renderer_chosen,
};
pub use presentation::Presentation;
pub use strip::RevealStrip;
pub use toplevel::{Decorations, ToplevelConfig};
pub use touch_typing::InputKind;
pub use window::{InputEvent, InputHook};
