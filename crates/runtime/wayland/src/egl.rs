//! EGL: one context shared by every window, and an EGL window surface per shown Wayland surface.
//!
//! Each window's renderer makes its own surface current before drawing, so all windows render
//! through the one context. The context outlives the surfaces: shaders and glyph atlases stay
//! warm when a window is hidden and shown again.
//!
//! A lost context (a GPU reset, or a driver that dropped its video memory over a suspend) is
//! detected after a failed render ([`EglContext::lost`]) and replaced in place
//! ([`EglContext::recreate`]); the windows rebuild their renderers on the new one.

use std::{
    cell::{Cell, RefCell},
    ffi::{CStr, c_void},
    mem,
    num::NonZeroU32,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
};

use i_slint_renderer_femtovg::opengl::release_share_group;
use khronos_egl as egl;
use slint::{PhysicalSize, platform::femtovg_renderer::OpenGLInterface};
use wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};
use wayland_egl::WlEglSurface;

use crate::{Error, scale::to_i32};

const PLATFORM_WAYLAND_KHR: egl::Enum = 0x31D8;

// EGL_EXT_create_context_robustness
const CONTEXT_RESET_NOTIFICATION_STRATEGY: egl::Int = 0x3138;
const LOSE_CONTEXT_ON_RESET: egl::Int = 0x31BF;
const GL_NO_ERROR: u32 = 0;

/// Group numbers for [`OpenGLInterface::share_group`]: a recreated context starts a new group,
/// so it never meets the programs of the lost one, whatever address its owner has.
static NEXT_GROUP: AtomicUsize = AtomicUsize::new(1);

/// A context loss made on purpose, for tests: `Handle::inject_context_loss`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Injected {
    No,
    /// The next swap fails with a lost context, and a new context can be made.
    Recoverable,
    /// As above, but no new context can be made.
    Unrecoverable,
}

pub(crate) struct EglContext {
    egl: egl::Instance<egl::Static>,
    display: egl::Display,
    config: egl::Config,
    /// `None` after a loss that couldn't be recovered from.
    context: Cell<Option<egl::Context>>,
    /// Whether the context was made with reset notification, so `glGetGraphicsResetStatus` works.
    robust: Cell<bool>,
    group: Cell<usize>,
    /// Set when a swap saw a reset status: the driver reports it once, and then turns every GL
    /// call into a no-op while the swaps go on succeeding, so nothing else would fail.
    reset_seen: Cell<bool>,
    injected: Cell<Injected>,
    // the EGL display refers to this connection's wl_display: keep it open as long as EGL is
    _connection: Connection,
}

impl EglContext {
    pub(crate) fn new(connection: &Connection) -> Result<Rc<Self>, Error> {
        let egl = egl::Instance::new(egl::Static);
        let native = connection.backend().display_ptr().cast::<c_void>();
        // SAFETY: `native` is the live wl_display of `connection`, which this context keeps open
        // for as long as the EGL display exists.
        let display =
            unsafe { egl.get_platform_display(PLATFORM_WAYLAND_KHR, native, &[egl::ATTRIB_NONE]) }
                .map_err(Error::egl("eglGetPlatformDisplay"))?;
        egl.initialize(display)
            .map_err(Error::egl("eglInitialize"))?;
        egl.bind_api(egl::OPENGL_ES_API)
            .map_err(Error::egl("eglBindAPI"))?;
        #[rustfmt::skip]
        let attributes = [
            egl::SURFACE_TYPE, egl::WINDOW_BIT,
            egl::RENDERABLE_TYPE, egl::OPENGL_ES3_BIT,
            egl::RED_SIZE, 8, egl::GREEN_SIZE, 8, egl::BLUE_SIZE, 8,
            // shadows and rounded corners are translucent
            egl::ALPHA_SIZE, 8,
            egl::STENCIL_SIZE, 8,
            egl::NONE,
        ];
        let config = egl
            .choose_first_config(display, &attributes)
            .map_err(Error::egl("eglChooseConfig"))?
            .ok_or(Error::NoEglConfig)?;
        let (context, robust) = create_context(&egl, display, config)?;
        let context = Rc::new(Self {
            egl,
            display,
            config,
            context: Cell::new(Some(context)),
            robust: Cell::new(robust),
            group: Cell::new(NEXT_GROUP.fetch_add(1, Ordering::Relaxed)),
            reset_seen: Cell::new(false),
            injected: Cell::new(Injected::No),
            _connection: connection.clone(),
        });
        // renderers load their GL functions when they are built, before any surface exists
        context.make_current(None)?;
        Ok(context)
    }

    /// Makes the context current on `surface`; with no context (between [`Self::discard`] and
    /// [`Self::recreate`]) it releases the thread instead, since EGL takes no surface without one.
    fn make_current(&self, surface: Option<egl::Surface>) -> Result<(), Error> {
        let context = self.context.get();
        let surface = surface.filter(|_| context.is_some());
        self.egl
            .make_current(self.display, surface, surface, context)
            .map_err(Error::egl("eglMakeCurrent"))
    }

    /// Whether the windows can still draw with it: `false` after a loss that couldn't be
    /// recovered from.
    pub(crate) fn usable(&self) -> bool {
        self.context.get().is_some()
    }

    /// Whether the context was lost: EGL says so on a make-current, the driver's reset status
    /// is not "no error", or a swap saw one. Asked after a failed render only, so a healthy shell
    /// never asks.
    pub(crate) fn lost(&self) -> bool {
        if self.injected.get() != Injected::No || self.reset_seen.get() {
            return true;
        }
        match self.make_current(None) {
            Err(Error::Egl { source, .. }) => source == egl::Error::ContextLost,
            Err(_) => false,
            Ok(()) => self.robust.get() && self.reset_status() != GL_NO_ERROR,
        }
    }

    /// The reset status of the current context; 0 when the function isn't there. The EXT name
    /// comes first: `EGL_EXT_create_context_robustness` pairs with `GL_EXT_robustness`, while the
    /// core name is GLES 3.2 only and glvnd answers any name with a stub that returns 0.
    fn reset_status(&self) -> u32 {
        let function = [
            "glGetGraphicsResetStatusEXT",
            "glGetGraphicsResetStatusKHR",
            "glGetGraphicsResetStatus",
        ]
        .into_iter()
        .find_map(|name| self.egl.get_proc_address(name));
        let Some(function) = function else {
            return GL_NO_ERROR;
        };
        // SAFETY: the three names share one signature (no arguments, a GLenum back). EGL may
        // return a stub that returns 0 for a name the driver lacks, which reads as "no reset".
        // The call needs a current context: `lost` has just made it current, and a swap has it
        // current already.
        let function: extern "system" fn() -> u32 = unsafe { mem::transmute(function) };
        function()
    }

    /// Destroys the lost context and leaves no context current, so that the windows' renderers can
    /// be cleared: what they delete goes nowhere, instead of landing on the objects of the next
    /// context. Until [`Self::recreate`] the windows' `ensure_current` releases the thread.
    pub(crate) fn discard(&self) {
        self.reset_seen.set(false);
        // the old group's programs go when the last window has cleared its renderer
        release_share_group(self.group.get());
        let old = self.context.take();
        if let Err(error) = self.egl.make_current(self.display, None, None, None) {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "releasing the lost EGL context"
            );
        }
        if let Some(old) = old
            && let Err(error) = self.egl.destroy_context(self.display, old)
        {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "destroying the lost EGL context"
            );
        }
    }

    /// Makes a new context, in a new share group, after [`Self::discard`]. The windows' renderers
    /// are the caller's to rebuild. After an error the context is unusable ([`Self::usable`]).
    pub(crate) fn recreate(&self) -> Result<(), Error> {
        if self.injected.replace(Injected::No) == Injected::Unrecoverable {
            return Err(Error::Egl {
                call: "eglCreateContext",
                source: egl::Error::BadAlloc,
            });
        }
        let (context, robust) = create_context(&self.egl, self.display, self.config)?;
        self.context.set(Some(context));
        self.robust.set(robust);
        self.group.set(NEXT_GROUP.fetch_add(1, Ordering::Relaxed));
        self.make_current(None)
    }

    /// Marks the context unusable, after a recovery that failed.
    pub(crate) fn give_up(&self) {
        release_share_group(self.group.get());
        if let Some(context) = self.context.take()
            && let Err(error) = self.egl.destroy_context(self.display, context)
        {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "destroying the EGL context"
            );
        }
    }

    /// How many GL programs the context's share group holds, 0 without the function or a context.
    /// Program names are handed out from 1, and only a few are ever linked.
    pub(crate) fn program_count(&self) -> usize {
        const SEARCHED: u32 = 64;
        if self.make_current(None).is_err() {
            return 0;
        }
        let Some(function) = self.egl.get_proc_address("glIsProgram") else {
            return 0;
        };
        // SAFETY: glIsProgram takes a GLuint and returns a GLboolean (an unsigned byte) in every
        // GL and GLES version. The context is current from the `make_current` above.
        let is_program: extern "system" fn(u32) -> u8 = unsafe { mem::transmute(function) };
        (1..=SEARCHED).filter(|name| is_program(*name) != 0).count()
    }

    /// Makes the next swap fail as a lost context does.
    pub(crate) fn inject_loss(&self, recoverable: bool) {
        self.injected.set(if recoverable {
            Injected::Recoverable
        } else {
            Injected::Unrecoverable
        });
    }
}

/// A context asking for notification of a reset where `EGL_EXT_create_context_robustness` is
/// there, otherwise a plain one; whether it has the notification comes with it.
fn create_context(
    egl: &egl::Instance<egl::Static>,
    display: egl::Display,
    config: egl::Config,
) -> Result<(egl::Context, bool), Error> {
    let robustness = egl
        .query_string(Some(display), egl::EXTENSIONS)
        .is_ok_and(|extensions| {
            extensions
                .to_string_lossy()
                .split(' ')
                .any(|name| name == "EGL_EXT_create_context_robustness")
        });
    if robustness {
        let robust = egl.create_context(
            display,
            config,
            None,
            &[
                egl::CONTEXT_MAJOR_VERSION,
                3,
                CONTEXT_RESET_NOTIFICATION_STRATEGY,
                LOSE_CONTEXT_ON_RESET,
                egl::NONE,
            ],
        );
        match robust {
            Ok(context) => return Ok((context, true)),
            Err(error) => tracing::debug!(
                error = &error as &dyn std::error::Error,
                "no EGL context with reset notification, making a plain one"
            ),
        }
    }
    let context = egl
        .create_context(
            display,
            config,
            None,
            &[egl::CONTEXT_MAJOR_VERSION, 3, egl::NONE],
        )
        .map_err(Error::egl("eglCreateContext"))?;
    Ok((context, false))
}

impl Drop for EglContext {
    fn drop(&mut self) {
        let released = self.egl.make_current(self.display, None, None, None);
        let Some(context) = self.context.get() else {
            return;
        };
        if let Err(error) = released.and_then(|()| self.egl.destroy_context(self.display, context))
        {
            tracing::debug!(
                error = &error as &dyn std::error::Error,
                "destroying the EGL context"
            );
        }
    }
}

struct Target {
    surface: egl::Surface,
    size: PhysicalSize,
    // after `surface` in the teardown order: EGL renders into it
    window: WlEglSurface,
}

/// The EGL side of one window: its window surface while the window is shown.
pub(crate) struct EglWindow {
    context: Rc<EglContext>,
    target: RefCell<Option<Target>>,
    /// Set by every swap, which commits a frame.
    presented: Cell<bool>,
}

impl EglWindow {
    pub(crate) fn new(context: Rc<EglContext>) -> Rc<Self> {
        Rc::new(Self {
            context,
            target: RefCell::new(None),
            presented: Cell::new(false),
        })
    }

    /// Whether a frame was swapped in since the last call.
    pub(crate) fn take_presented(&self) -> bool {
        self.presented.replace(false)
    }

    pub(crate) fn attach(&self, surface: &WlSurface, size: PhysicalSize) -> Result<(), Error> {
        self.detach();
        let window = WlEglSurface::new(surface.id(), to_i32(size.width), to_i32(size.height))
            .map_err(Error::EglWindow)?;
        let context = &self.context;
        let native = window.ptr().cast_mut().cast::<c_void>();
        // SAFETY: `native` is the wl_egl_window of `window`, which `Target` keeps alive until the
        // EGL surface is destroyed in `detach`.
        let egl_surface = unsafe {
            context
                .egl
                .create_window_surface(context.display, context.config, native, None)
        }
        .map_err(Error::egl("eglCreateWindowSurface"))?;
        *self.target.borrow_mut() = Some(Target {
            surface: egl_surface,
            size,
            window,
        });
        context.make_current(Some(egl_surface))?;
        // frames are paced by frame callbacks; a blocking swap would stall the event loop
        context
            .egl
            .swap_interval(context.display, 0)
            .map_err(Error::egl("eglSwapInterval"))
    }

    /// Destroys the EGL surface; the Wayland surface may be destroyed afterwards.
    pub(crate) fn detach(&self) {
        let Some(target) = self.target.borrow_mut().take() else {
            return;
        };
        let context = &self.context;
        if let Err(error) = context.make_current(None) {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "releasing an EGL surface"
            );
        }
        if let Err(error) = context.egl.destroy_surface(context.display, target.surface) {
            tracing::warn!(
                error = &error as &dyn std::error::Error,
                "destroying an EGL surface"
            );
        }
    }

    pub(crate) fn resize(&self, size: PhysicalSize) {
        if let Some(target) = &mut *self.target.borrow_mut()
            && target.size != size
        {
            target
                .window
                .resize(to_i32(size.width), to_i32(size.height), 0, 0);
            target.size = size;
        }
    }
}

impl Drop for EglWindow {
    fn drop(&mut self) {
        // a window dropped while shown: its EGL surface goes before its Wayland surface
        self.detach();
    }
}

/// What the `FemtoVG` renderer of one window draws through.
pub(crate) struct GlInterface(pub(crate) Rc<EglWindow>);

// SAFETY: `ensure_current` makes this window's surface current on the shared context before the
// renderer issues GL calls, and `get_proc_address` returns EGL's function pointers unchanged.
unsafe impl OpenGLInterface for GlInterface {
    fn ensure_current(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let surface = self.0.target.borrow().as_ref().map(|target| target.surface);
        Ok(self.0.context.make_current(surface)?)
    }

    fn swap_buffers(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let context = &self.0.context;
        if context.injected.get() != Injected::No {
            return Err(Error::egl("eglSwapBuffers")(egl::Error::ContextLost).into());
        }
        if let Some(target) = &*self.0.target.borrow() {
            context
                .egl
                .swap_buffers(context.display, target.surface)
                .map_err(Error::egl("eglSwapBuffers"))?;
            self.0.presented.set(true);
        }
        // a lost robust context swaps without error; its reset status is the only sign
        if context.robust.get() && context.reset_status() != GL_NO_ERROR {
            context.reset_seen.set(true);
            return Err(Error::egl("eglSwapBuffers")(egl::Error::ContextLost).into());
        }
        Ok(())
    }

    // The platform sizes the EGL window to the rounded buffer size the canvas has too
    // (`Surface::apply_geometry`). Slint calls this after it with a truncated `logical × scale`,
    // a pixel short at fractional scales, which would cut a row and a column off every frame.
    fn resize(
        &self,
        _: NonZeroU32,
        _: NonZeroU32,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Ok(())
    }

    fn share_group(&self) -> Option<usize> {
        // one context serves every window, so all renderers can share one set of linked programs;
        // a recreated context is another group
        Some(self.0.context.group.get())
    }

    fn get_proc_address(&self, name: &CStr) -> *const c_void {
        name.to_str()
            .ok()
            .and_then(|name| self.0.context.egl.get_proc_address(name))
            .map_or(std::ptr::null(), |function| function as *const c_void)
    }
}
