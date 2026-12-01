//! A keymap in front of a `wl_keyboard.enter` that no keymap preceded.
//!
//! sctk drops an `enter` that comes before any `keymap`: it can't translate the pressed keys
//! without one, and says nothing. A compositor sends no keymap for a seat whose active keyboard
//! is gone (sway after the keyboard that was in use is unplugged, until another one sends a key),
//! so a shell that starts then would never learn which of its surfaces has the keyboard. This
//! wrapper around sctk's object data sends sctk a default keymap first, so the `enter` takes
//! effect at once; the compositor's own keymap replaces it when the first key brings it.

use std::any::Any;
use std::fmt;
use std::fs::File;
use std::io::Write as _;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Once};

use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::backend::protocol::{Argument, Message};
use wayland_client::backend::{Backend, ObjectData, ObjectId};
use xkbcommon::xkb;

/// The opcodes of `wl_keyboard`'s events.
const KEYMAP: u16 = 0;
const ENTER: u16 = 1;

/// `wl_keyboard.keymap_format.xkb_v1`.
const XKB_V1: u32 = 1;

/// Object data that forwards every event to `inner`, and sends it a default keymap before an
/// `enter` that no keymap preceded.
pub(crate) struct FirstKeymap {
    inner: Arc<dyn ObjectData>,
    keymapped: AtomicBool,
}

impl FirstKeymap {
    pub(crate) fn new(inner: Arc<dyn ObjectData>) -> Arc<Self> {
        compile_in_background();
        Arc::new(Self {
            inner,
            keymapped: AtomicBool::new(false),
        })
    }
}

impl ObjectData for FirstKeymap {
    fn event(
        self: Arc<Self>,
        backend: &Backend,
        message: Message<ObjectId, OwnedFd>,
    ) -> Option<Arc<dyn ObjectData>> {
        match message.opcode {
            KEYMAP => self.keymapped.store(true, Ordering::Relaxed),
            ENTER if !self.keymapped.swap(true, Ordering::Relaxed) => {
                if let Some(keymap) = default_keymap(message.sender_id.clone()) {
                    tracing::debug!("a keyboard enter before any keymap: using the default keymap");
                    Arc::clone(&self.inner).event(backend, keymap);
                }
            }
            _ => {}
        }
        Arc::clone(&self.inner).event(backend, message)
    }

    fn destroyed(&self, object_id: ObjectId) {
        self.inner.destroyed(object_id);
    }

    // sctk reads its keyboard data back through the proxy, so it must see the inner object's
    fn data_as_any(&self) -> &dyn Any {
        self.inner.data_as_any()
    }

    fn debug(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FirstKeymap").finish_non_exhaustive()
    }
}

/// A `keymap` event from `keyboard` with the default layout (the environment's `XKB_DEFAULT_*`,
/// or `us`), or `None` when libxkbcommon can't make or hand over one: the `enter` then reaches
/// sctk unchanged.
fn default_keymap(keyboard: ObjectId) -> Option<Message<ObjectId, OwnedFd>> {
    let text = default_keymap_text()?;
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    let size = u32::try_from(bytes.len()).ok()?;
    let mut file = File::from(memfd_create("atria-default-keymap", MemfdFlags::CLOEXEC).ok()?);
    file.write_all(&bytes).ok()?;
    Some(Message {
        sender_id: keyboard,
        opcode: KEYMAP,
        args: [
            Argument::Uint(XKB_V1),
            Argument::Fd(OwnedFd::from(file)),
            Argument::Uint(size),
        ]
        .into_iter()
        .collect(),
    })
}

/// The default keymap's text, compiled once.
fn default_keymap_text() -> Option<&'static str> {
    static TEXT: LazyLock<Option<String>> = LazyLock::new(|| {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        xkb::Keymap::new_from_names(&context, "", "", "", "", None, xkb::COMPILE_NO_FLAGS)
            .map(|keymap| keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1))
    });
    TEXT.as_deref()
}

/// Compiles the default keymap on a thread that ends with it, so the first `enter` that needs it
/// finds it made instead of compiling it inside the event dispatch (tens of milliseconds).
fn compile_in_background() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        let spawned = std::thread::Builder::new()
            .name("keymap".into())
            .spawn(default_keymap_text);
        // a failed spawn leaves the compile to the first `enter`; the thread ends with the compile
        if let Err(error) = spawned {
            tracing::debug!(error = &error as &dyn std::error::Error, "no keymap thread");
        }
    });
}
