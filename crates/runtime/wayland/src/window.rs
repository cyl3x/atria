//! Slint's side of a window, a layer surface or a popup of one: the adapter Slint renders through.
//! It never touches Wayland itself: showing, hiding, resizing and moving are requests the event
//! loop carries out (`crate::state`), since Slint calls the adapter from inside the platform's own
//! event dispatch.

use std::{
    cell::{Cell, OnceCell, RefCell},
    panic::{AssertUnwindSafe, catch_unwind},
    rc::{Rc, Weak},
    time::Instant,
};

use i_slint_core::{
    InternalToken,
    cursor::{MouseCursorHandling, MouseCursorInner},
    graphics::Image,
    renderer::RendererSealed,
    window::{DragRequest, InputMethodRequest, WindowAdapterInternal, WindowInner, WindowKind},
};
use i_slint_renderer_femtovg::{FemtoVGOpenGLRendererExt, FemtoVGRendererExt};
use slint::{
    LogicalSize, PhysicalSize, PlatformError, SharedString, WindowPosition, WindowSize,
    platform::{
        Renderer, WindowAdapter, WindowEvent, WindowProperties,
        femtovg_renderer::FemtoVGRenderer,
        software_renderer::{RepaintBufferType, SoftwareRenderer},
    },
};
use smithay_client_toolkit::shm::Shm;
use wayland_client::protocol::{wl_data_device_manager::DndAction, wl_surface::WlSurface};

use crate::{
    BlurRegion, Error, FrameStats, InputKind, LayerConfig, Rect,
    clipboard::Clipboard,
    cursor::Cursor,
    drag::{Origin, Refusal},
    egl::{EglWindow, GlInterface},
    frames::FrameCounter,
    keys::{KeyAction, KeyModifiers},
    platform::{Output, Shared},
    presentation::{Presentation, PresentedHook, Waiters},
    scale::{ceil_u32, round_i32, to_physical},
    shm::ShmTarget,
    state::drag_source::Offer,
    toplevel::{self, ToplevelConfig},
};

/// What a window's render committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Committed {
    /// Nothing, so no frame callback comes.
    Nothing,
    /// A frame without damage, which compositors don't present.
    Unchanged,
    /// A frame with damage.
    Changed,
}

/// What a window asks the Wayland side to do.
pub(crate) enum Request {
    Show(Weak<LayerWindow>),
    Hide(Weak<LayerWindow>),
    /// The content's preferred size changed, or a toplevel's title or limits.
    Fit(Weak<LayerWindow>),
    /// The layer or toplevel config changed: a shown window is moved, or gets a new surface.
    Reconfigure(Weak<LayerWindow>),
    /// The cursor Slint shows over the window changed.
    Cursor(Weak<LayerWindow>),
    /// The parts of the window that take pointer input changed.
    InputRegion(Weak<LayerWindow>),
    /// The regions whose background is blurred changed.
    Blur(Weak<LayerWindow>),
    /// Whether the window keeps the session from going idle changed.
    IdleInhibit(Weak<LayerWindow>),
    /// The window wants an xdg-activation token; `done` gets it, or `None`.
    ActivationToken {
        window: Weak<LayerWindow>,
        done: Box<dyn FnOnce(Option<String>)>,
    },
    /// Where a popup asks to be in its parent changed.
    Move(Weak<LayerWindow>),
    /// A text field of the window gained or lost the focus.
    Keyboard(Weak<LayerWindow>),
    /// A finger down and up at `position`, for the tests (`Handle::tap`).
    Tap {
        window: Weak<LayerWindow>,
        position: (f64, f64),
    },
    /// End touch typing (`Handle::dismiss_touch_typing`).
    DismissTouchTyping,
    /// Make a reveal strip (`Handle::reveal_strip`).
    AddStrip(crate::strip::StripSpec),
    /// Remove the reveal strip with this id (its guard was dropped).
    RemoveStrip(u64),
    /// A `DragArea` of the window starts a drag out of it, which `start_drag` took over.
    StartDrag(Box<StartDrag>),
    /// End the drag out of a window that is asked for or under way.
    CancelDrag,
    /// Lock the session.
    LockSession,
    /// Unlock the session.
    UnlockSession,
    /// Press, release or tap a key, as if the keyboard did, for the window with the keyboard or,
    /// with none, for `from`; for none of them when it is, or is a popup of, one of `except`.
    Key {
        from: Weak<LayerWindow>,
        except: Vec<Weak<LayerWindow>>,
        text: SharedString,
        modifiers: KeyModifiers,
        action: KeyAction,
    },
}

/// A drag out of a window, as its `DragArea` asked for it.
pub(crate) struct StartDrag {
    /// The window whose Slint window has the drag to report to.
    pub(crate) window: Weak<LayerWindow>,
    pub(crate) offer: Offer,
    pub(crate) actions: DndAction,
    pub(crate) image: Image,
    /// Where the image is from the pointer, as Slint draws it in the window.
    pub(crate) image_offset: (i32, i32),
    pub(crate) origin: Origin,
}

/// An input event a window's hook is shown before Slint gets it.
#[derive(Debug, Clone, Copy)]
pub enum InputEvent<'a> {
    /// A key pressed or released, as Slint takes it: a [`slint::platform::Key`] or typed text.
    Key {
        /// The key.
        text: &'a SharedString,
        /// Whether it went down.
        pressed: bool,
        /// Whether it is a repeat of a held key: pressed again, with no release in between.
        repeat: bool,
    },
    /// The pointer moved over the window or one of its popups.
    PointerMoved,
}

/// A window's input hook, set with [`Handle::set_input_hook`](crate::Handle::set_input_hook): it
/// gets the Slint window the event is for (a popup of the hooked window for events in the popup)
/// and says whether it took the event, which then never reaches Slint.
pub type InputHook = dyn Fn(&slint::Window, InputEvent<'_>) -> bool;

/// Told whether the window has the keyboard.
type KeyboardHook = dyn Fn(bool);

/// Told that an Escape reached nothing in the window.
type EscapeHook = dyn Fn();

/// Told whether the pointer is over the window or one of its popups.
type PointerOverHook = dyn Fn(bool);

/// What a scroll gesture was made with, as the compositor says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollSource {
    /// A wheel notch, or a tilt of the wheel.
    Wheel,
    /// Fingers on a touchpad or touch surface.
    Finger,
    /// A continuous scroll that isn't fingers, such as a trackpoint with a button held.
    Continuous,
}

/// The scroll event about to be dispatched: its source, and whether it ends the gesture (the
/// fingers lifted).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scroll {
    /// What made the gesture.
    pub source: ScrollSource,
    /// Whether this event ends it.
    pub stopped: bool,
}

/// Told the source of each scroll event before Slint gets it.
type ScrollHook = dyn Fn(Scroll);

/// Told whether the compositor can blur the window's background.
type BlurHook = dyn Fn(bool);

/// Run before each frame of the window or one of its popups, with the Slint window it is for.
type BeforeFrameHook = dyn Fn(&slint::Window);

/// Told the output the window is on.
type OutputHook = dyn Fn(Option<Output>);

/// Slint's software renderer drawing into `wl_shm` buffers.
struct Software {
    renderer: SoftwareRenderer,
    target: ShmTarget,
}

impl Software {
    fn new() -> Self {
        Self {
            renderer: SoftwareRenderer::new_with_repaint_buffer_type(
                RepaintBufferType::SwappedBuffers,
            ),
            target: ShmTarget::new(),
        }
    }
}

/// How a window draws: `FemtoVG` through EGL, or Slint's software renderer into `wl_shm` buffers.
enum Drawing {
    Gl {
        renderer: FemtoVGRenderer,
        egl: Rc<EglWindow>,
        /// Set when the GPU context was lost and couldn't be made again: from then on the window
        /// draws with this, and `renderer` stays idle.
        software: OnceCell<Box<Software>>,
    },
    Software(Software),
}

impl Drawing {
    /// The software renderer, when it is the one drawing.
    fn software(&self) -> Option<&Software> {
        match self {
            Self::Gl { software, .. } => software.get().map(|software| &**software),
            Self::Software(software) => Some(software),
        }
    }

    fn renderer(&self) -> &dyn Renderer {
        match self {
            Self::Gl {
                renderer, software, ..
            } => software
                .get()
                .map_or(renderer as &dyn Renderer, |software| &software.renderer),
            Self::Software(software) => &software.renderer,
        }
    }

    fn set_window_adapter(&self, adapter: &Rc<dyn WindowAdapter>) {
        match self {
            Self::Gl { renderer, .. } => renderer.set_window_adapter(adapter),
            Self::Software(software) => software.renderer.set_window_adapter(adapter),
        }
    }
}

pub(crate) struct LayerWindow {
    window: slint::Window,
    drawing: Drawing,
    size: Cell<PhysicalSize>,
    /// Slint asked for a frame: something the window shows changed, an animation step included.
    redraw: Cell<bool>,
    /// The renderer dropped what it held on the GPU while the window is hidden
    /// ([`Self::release_gl`]); [`Self::restore_gl`] builds it again.
    released: Cell<bool>,
    frames: FrameCounter,
    /// When the first frame was committed.
    first_frame: Cell<Option<Instant>>,
    /// `CLOCK_MONOTONIC` nanoseconds of the last commit.
    last_frame_ns: Cell<Option<u64>>,
    /// `CLOCK_MONOTONIC` nanoseconds of the first commit since the surface was created; cleared
    /// when the surface goes.
    shown_frame_ns: Cell<Option<u64>>,
    /// Runs once, at the first frame's commit.
    on_first_frame: RefCell<Option<Box<dyn FnOnce()>>>,
    /// Run once, at the next frame's commit; empty unless something awaits a frame.
    after_next_frame: RefCell<Vec<Box<dyn FnOnce()>>>,
    /// Wait for a frame to be presented on an output.
    presentation: RefCell<Waiters>,
    /// Wait for the next frame's commit.
    committed: RefCell<Vec<PresentedHook>>,
    /// Told whenever the window gains or loses the keyboard.
    on_keyboard: RefCell<Option<Rc<KeyboardHook>>>,
    /// Told when an Escape press no element of the window accepted.
    on_unhandled_escape: RefCell<Option<Rc<EscapeHook>>>,
    on_pointer_over: RefCell<Option<Rc<PointerOverHook>>>,
    /// Told what each scroll event is, before it is dispatched.
    on_scroll: RefCell<Option<Rc<ScrollHook>>>,
    /// Whether the pointer is over the window or one of its popups, as last told.
    pointer_over: Cell<bool>,
    has_keyboard: Cell<bool>,
    /// Told the output the surface is on, when that changes.
    on_output: RefCell<Option<Rc<OutputHook>>>,
    /// What `on_output` was last told.
    told_output: RefCell<Option<Output>>,
    /// Where the pointer is over this surface, in logical pixels; `None` while it is elsewhere.
    pointer: Cell<Option<(f64, f64)>>,
    /// Whether a finger went down in the window since its text field's focus last ended.
    touched: Cell<bool>,
    /// The kind of the focused text field, as Slint last told; meaningful while one has the focus.
    input_kind: Cell<InputKind>,
    /// The content's preferred logical size, from its layout.
    preferred: Cell<(u32, u32)>,
    config: RefCell<LayerConfig>,
    /// Set when the window is a toplevel instead of a layer surface.
    toplevel: RefCell<Option<ToplevelConfig>>,
    /// The title and the layout's limits, which a toplevel tells the compositor.
    properties: RefCell<toplevel::Properties>,
    /// `None` for the whole window.
    input_region: RefCell<Option<Vec<Rect>>>,
    blur_regions: RefCell<Vec<BlurRegion>>,
    before_frame: RefCell<Option<Rc<BeforeFrameHook>>>,
    on_blur_active: RefCell<Option<Rc<BlurHook>>>,
    /// What `on_blur_active` was last told.
    blur_active: Cell<bool>,
    idle_inhibit: Cell<bool>,
    /// The output whose lock surface this window is, for a lock window; `None` for the others.
    lock_output: RefCell<Option<String>>,
    cursor: Cell<Cursor>,
    /// Sees keys and pointer motion before Slint does; `None` for a window nobody hooked, which
    /// costs one check per event.
    input_hook: RefCell<Option<Rc<InputHook>>>,
    /// `None` for a layer surface.
    popup: Option<Popup>,
    shared: Rc<Shared>,
    this: Weak<Self>,
}

/// What makes a window a popup: Slint's `PopupWindow`, shown as an `xdg_popup`.
pub(crate) struct Popup {
    /// The window whose hook made it; Slint keeps it among that window's popups.
    owner: Weak<LayerWindow>,
    /// A tooltip takes neither input nor a grab.
    tooltip: bool,
    /// Where Slint asks for it, in logical pixels of the window it opens from.
    position: Cell<(i32, i32)>,
    /// Where the compositor put it, as the last `xdg_popup.configure` said, in logical pixels of
    /// the surface it opens from; it flips and slides a popup, so this may differ from `position`.
    placed: Cell<Option<(i32, i32)>>,
    /// The window of the surface it opens from: a layer surface or toplevel, or the popup it is
    /// nested in.
    parent: RefCell<Weak<LayerWindow>>,
}

impl Popup {
    pub(crate) fn owner(&self) -> Option<Rc<LayerWindow>> {
        self.owner.upgrade()
    }

    pub(crate) fn is_tooltip(&self) -> bool {
        self.tooltip
    }

    pub(crate) fn position(&self) -> (i32, i32) {
        self.position.get()
    }

    pub(crate) fn place(&self, placed: (i32, i32)) {
        self.placed.set(Some(placed));
    }

    pub(crate) fn set_parent(&self, parent: Weak<LayerWindow>) {
        *self.parent.borrow_mut() = parent;
    }

    /// Where the popup is in the surface it opens from: the compositor's placement, or where
    /// Slint asks for it until the first configure.
    fn origin(&self) -> (i32, i32) {
        self.placed.get().unwrap_or_else(|| self.position.get())
    }
}

impl LayerWindow {
    /// Where a popup is in the layer surface or toplevel it hangs from, through the popups it is
    /// nested in, with that window; `None` for a window that isn't a popup or whose parent is gone.
    pub(crate) fn popup_origin_in_root(self: &Rc<Self>) -> Option<((i32, i32), Rc<Self>)> {
        let popup = self.popup.as_ref()?;
        let (x, y) = popup.origin();
        let parent = popup.parent.borrow().upgrade();
        match parent.and_then(|parent| parent.popup_origin_in_root()) {
            Some(((parent_x, parent_y), root)) => Some((
                (parent_x.saturating_add(x), parent_y.saturating_add(y)),
                root,
            )),
            None => Some(((x, y), popup.parent.borrow().upgrade()?)),
        }
    }

    pub(crate) fn new(shared: Rc<Shared>) -> Result<Rc<Self>, PlatformError> {
        Self::with(shared, None)
    }

    /// A popup `owner`'s hook makes, at its owner's scale until its surface has one.
    fn popup_of(owner: &Self, tooltip: bool) -> Result<Rc<Self>, PlatformError> {
        let popup = Popup {
            owner: Weak::clone(&owner.this),
            tooltip,
            position: Cell::new((0, 0)),
            placed: Cell::new(None),
            parent: RefCell::new(Weak::new()),
        };
        let window = Self::with(Rc::clone(&owner.shared), Some(popup))?;
        owner.shared.register(&window);
        // Slint measures the popup's text before it introduces renderer and window, which it does
        // only when it shows the popup; a renderer without its window measures nothing
        let adapter: Rc<dyn WindowAdapter> = Rc::<Self>::clone(&window);
        window.drawing.set_window_adapter(&adapter);
        window
            .window
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: owner.window.scale_factor(),
            });
        Ok(window)
    }

    fn with(shared: Rc<Shared>, popup: Option<Popup>) -> Result<Rc<Self>, PlatformError> {
        let drawing = match shared.egl.as_ref().filter(|context| context.usable()) {
            Some(context) => {
                let egl = EglWindow::new(Rc::clone(context));
                let renderer = FemtoVGRenderer::new(GlInterface(Rc::clone(&egl)))?;
                Drawing::Gl {
                    renderer,
                    egl,
                    software: OnceCell::new(),
                }
            }
            None => Drawing::Software(Software::new()),
        };
        Ok(Rc::new_cyclic(|this: &Weak<Self>| Self {
            window: slint::Window::new(Weak::<Self>::clone(this)),
            drawing,
            size: Cell::new(PhysicalSize::new(1, 1)),
            redraw: Cell::new(false),
            released: Cell::new(false),
            frames: FrameCounter::new(),
            first_frame: Cell::new(None),
            last_frame_ns: Cell::new(None),
            shown_frame_ns: Cell::new(None),
            on_first_frame: RefCell::new(None),
            after_next_frame: RefCell::new(Vec::new()),
            presentation: RefCell::default(),
            committed: RefCell::default(),
            on_keyboard: RefCell::new(None),
            on_pointer_over: RefCell::new(None),
            on_scroll: RefCell::new(None),
            pointer_over: Cell::new(false),
            has_keyboard: Cell::new(false),
            on_output: RefCell::new(None),
            told_output: RefCell::new(None),
            pointer: Cell::new(None),
            touched: Cell::new(false),
            input_kind: Cell::new(InputKind::Text),
            preferred: Cell::new((1, 1)),
            config: RefCell::new(LayerConfig::default()),
            toplevel: RefCell::new(None),
            properties: RefCell::default(),
            input_region: RefCell::new(None),
            blur_regions: RefCell::new(Vec::new()),
            before_frame: RefCell::new(None),
            on_blur_active: RefCell::new(None),
            blur_active: Cell::new(false),
            idle_inhibit: Cell::new(false),
            lock_output: RefCell::new(None),
            cursor: Cell::new(Cursor::default()),
            input_hook: RefCell::new(None),
            on_unhandled_escape: RefCell::new(None),
            popup,
            shared,
            this: Weak::clone(this),
        }))
    }

    pub(crate) fn popup(&self) -> Option<&Popup> {
        self.popup.as_ref()
    }

    /// Gives the window what it draws into, for a surface of `size`; the first configure.
    pub(crate) fn attach(&self, surface: &WlSurface, size: PhysicalSize) -> Result<(), Error> {
        match (&self.drawing, self.drawing.software()) {
            (_, Some(software)) => {
                software.target.resize(size);
                Ok(())
            }
            (Drawing::Gl { egl, .. }, None) => egl.attach(surface, size),
            (Drawing::Software(_), None) => Ok(()),
        }
    }

    /// Follows the surface's new physical `size`.
    pub(crate) fn resize(&self, size: PhysicalSize) {
        match (&self.drawing, self.drawing.software()) {
            (_, Some(Software { renderer, target })) => {
                if target.resize(size) {
                    // the repaint cache describes buffers of the old size
                    renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                    renderer.set_repaint_buffer_type(RepaintBufferType::SwappedBuffers);
                }
            }
            (Drawing::Gl { egl, .. }, None) => egl.resize(size),
            (Drawing::Software(_), None) => {}
        }
    }

    /// Lets go of what `attach` gave, before the Wayland surface goes.
    pub(crate) fn detach(&self) {
        match (&self.drawing, self.drawing.software()) {
            (_, Some(Software { renderer, target })) => {
                target.release();
                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                renderer.set_repaint_buffer_type(RepaintBufferType::SwappedBuffers);
            }
            (Drawing::Gl { egl, .. }, None) => egl.detach(),
            (Drawing::Software(_), None) => {}
        }
    }

    /// Whether a frame could be drawn now: software rendering needs a buffer the compositor
    /// released.
    pub(crate) fn can_render(&self) -> bool {
        self.drawing
            .software()
            .is_none_or(|software| software.target.is_free())
    }

    pub(crate) fn config(&self) -> LayerConfig {
        self.config.borrow().clone()
    }

    /// Makes the window a layer surface placed by `config`.
    pub(crate) fn set_config(&self, config: LayerConfig) {
        *self.config.borrow_mut() = config;
        *self.toplevel.borrow_mut() = None;
        self.request(Request::Reconfigure);
    }

    pub(crate) fn toplevel(&self) -> Option<ToplevelConfig> {
        self.toplevel.borrow().clone()
    }

    /// Makes the window a toplevel set up by `config`.
    pub(crate) fn set_toplevel(&self, config: ToplevelConfig) {
        *self.toplevel.borrow_mut() = Some(config);
        self.request(Request::Reconfigure);
    }

    pub(crate) fn title(&self) -> SharedString {
        self.properties.borrow().title.clone()
    }

    pub(crate) fn limits(&self) -> (Option<LogicalSize>, Option<LogicalSize>) {
        let properties = self.properties.borrow();
        (properties.min, properties.max)
    }

    pub(crate) fn input_region(&self) -> Option<Vec<Rect>> {
        self.input_region.borrow().clone()
    }

    pub(crate) fn set_input_region(&self, region: Option<Vec<Rect>>) {
        if *self.input_region.borrow() != region {
            *self.input_region.borrow_mut() = region;
            self.request(Request::InputRegion);
        }
    }

    pub(crate) fn blur_regions(&self) -> Vec<BlurRegion> {
        self.blur_regions.borrow().clone()
    }

    pub(crate) fn set_blur_regions(&self, regions: Vec<BlurRegion>) {
        if *self.blur_regions.borrow() != regions {
            *self.blur_regions.borrow_mut() = regions;
            self.request(Request::Blur);
        }
    }

    pub(crate) fn set_before_frame(&self, hook: Rc<BeforeFrameHook>) {
        *self.before_frame.borrow_mut() = Some(hook);
    }

    /// Runs the hook of the window this one is, or a popup of, with this window.
    pub(crate) fn run_before_frame(self: &Rc<Self>) {
        let hook = self.root().before_frame.borrow().clone();
        if let Some(hook) = hook {
            hook(self.window());
        }
    }

    pub(crate) fn set_on_blur_active(&self, hook: Rc<BlurHook>) {
        *self.on_blur_active.borrow_mut() = Some(hook);
    }

    /// Tells the hook, if there is one, whether the compositor can blur the window now, unless it
    /// already knows.
    pub(crate) fn blur_active_changed(&self, active: bool) {
        if self.blur_active.replace(active) == active {
            return;
        }
        let hook = self.on_blur_active.borrow().clone();
        if let Some(hook) = hook {
            hook(active);
        }
    }

    pub(crate) fn idle_inhibit(&self) -> bool {
        self.idle_inhibit.get()
    }

    pub(crate) fn request_activation_token(&self, done: Box<dyn FnOnce(Option<String>)>) {
        self.shared
            .requests
            .borrow_mut()
            .push(Request::ActivationToken {
                window: Weak::clone(&self.this),
                done,
            });
    }

    pub(crate) fn set_idle_inhibit(&self, inhibit: bool) {
        if self.idle_inhibit.replace(inhibit) != inhibit {
            self.request(Request::IdleInhibit);
        }
    }

    /// The hook of this window, or of the window a popup belongs to.
    pub(crate) fn input_hook(&self) -> Option<Rc<InputHook>> {
        match self.popup.as_ref().and_then(Popup::owner) {
            Some(owner) => owner.input_hook.borrow().clone(),
            None => self.input_hook.borrow().clone(),
        }
    }

    pub(crate) fn set_input_hook(&self, hook: Rc<InputHook>) {
        *self.input_hook.borrow_mut() = Some(hook);
    }

    pub(crate) fn lock_output(&self) -> Option<String> {
        self.lock_output.borrow().clone()
    }

    pub(crate) fn is_lock_window(&self) -> bool {
        self.lock_output.borrow().is_some()
    }

    pub(crate) fn set_lock_output(&self, output: String) {
        *self.lock_output.borrow_mut() = Some(output);
    }

    pub(crate) fn cursor(&self) -> Cursor {
        self.cursor.get()
    }

    pub(crate) fn preferred_size(&self) -> (u32, u32) {
        self.preferred.get()
    }

    pub(crate) fn set_physical_size(&self, size: PhysicalSize) {
        self.size.set(size);
    }

    pub(crate) fn frame_stats(&self) -> FrameStats {
        FrameStats {
            first_frame: self.first_frame.get(),
            last_frame_ns: self.last_frame_ns.get(),
            shown_frame_ns: self.shown_frame_ns.get(),
            ..self.frames.stats(Instant::now())
        }
    }

    /// Whether a frame was committed since the surface was made.
    pub(crate) fn has_presented(&self) -> bool {
        self.shown_frame_ns.get().is_some()
    }

    /// Forgets the first frame of this showing: the surface is gone, so the next frame starts
    /// another. A frame that waited to be presented or committed never will be.
    pub(crate) fn surface_removed(&self) {
        self.shown_frame_ns.set(None);
        self.touched.set(false);
        self.pointer_over_changed(false);
        self.blur_active_changed(false);
        let mut hooks = self.presentation.borrow_mut().discarded();
        hooks.append(&mut self.committed.take());
        for hook in hooks {
            hook(Presentation::Discarded);
        }
    }

    /// Runs `hook` once a frame drawn from now on is committed, and asks for one.
    pub(crate) fn add_after_committed(&self, hook: PresentedHook) {
        self.committed.borrow_mut().push(hook);
        self.redraw.set(true);
    }

    /// Runs `hook` once a frame drawn from now on is presented, and asks for one.
    pub(crate) fn add_after_presented(&self, hook: PresentedHook) {
        self.presentation.borrow_mut().add(hook);
        self.redraw.set(true);
    }

    /// The number of the frame being drawn, if a hook waits for it to be presented.
    pub(crate) fn presentation_frame(&self) -> Option<u64> {
        self.presentation.borrow_mut().frame()
    }

    /// Frame `frame` was presented: the hooks it counts for run.
    pub(crate) fn frame_presented(&self, frame: u64) {
        let hooks = self.presentation.borrow_mut().presented(frame);
        for hook in hooks {
            hook(Presentation::Presented);
        }
    }

    /// Runs `hook` when the first frame is committed, or never if it already was.
    pub(crate) fn set_on_first_frame(&self, hook: Box<dyn FnOnce()>) {
        if self.first_frame.get().is_none() {
            *self.on_first_frame.borrow_mut() = Some(hook);
        }
    }

    pub(crate) fn set_on_scroll(&self, hook: Rc<ScrollHook>) {
        *self.on_scroll.borrow_mut() = Some(hook);
    }

    /// Tells the hook of this window, or of the window a popup belongs to, what the scroll event
    /// about to be dispatched is.
    pub(crate) fn scrolling(&self, scroll: Scroll) {
        let hook = match self.popup.as_ref().and_then(Popup::owner) {
            Some(owner) => owner.on_scroll.borrow().clone(),
            None => self.on_scroll.borrow().clone(),
        };
        if let Some(hook) = hook {
            hook(scroll);
        }
    }

    pub(crate) fn set_on_pointer_over(&self, hook: Rc<PointerOverHook>) {
        *self.on_pointer_over.borrow_mut() = Some(hook);
    }

    /// The window this one is a popup of, through nested popups; the window itself for any other.
    pub(crate) fn root(self: &Rc<Self>) -> Rc<Self> {
        match self.popup.as_ref().and_then(Popup::owner) {
            Some(owner) => owner.root(),
            None => Rc::clone(self),
        }
    }

    /// Tells the hook, if there is one, that the pointer came over the window or left it, unless
    /// it already knows.
    pub(crate) fn pointer_over_changed(&self, over: bool) {
        if self.pointer_over.replace(over) == over {
            return;
        }
        let hook = self.on_pointer_over.borrow().clone();
        if let Some(hook) = hook {
            hook(over);
        }
    }

    pub(crate) fn set_on_unhandled_escape(&self, hook: Rc<EscapeHook>) {
        *self.on_unhandled_escape.borrow_mut() = Some(hook);
    }

    pub(crate) fn on_unhandled_escape(&self) -> Option<Rc<EscapeHook>> {
        self.on_unhandled_escape.borrow().clone()
    }

    pub(crate) fn set_on_keyboard(&self, hook: Rc<KeyboardHook>) {
        *self.on_keyboard.borrow_mut() = Some(hook);
    }

    pub(crate) fn set_on_output(&self, hook: Rc<OutputHook>) {
        *self.on_output.borrow_mut() = Some(hook);
        *self.told_output.borrow_mut() = None;
    }

    /// Tells the output hook, if there is one, the output the surface is on, unless it already
    /// knows. A surface that is on none keeps the last output told.
    pub(crate) fn output_changed(&self, output: Option<Output>) {
        let Some(output) = output else {
            return;
        };
        if self.told_output.borrow().as_ref() == Some(&output) {
            return;
        }
        *self.told_output.borrow_mut() = Some(output.clone());
        let hook = self.on_output.borrow().clone();
        if let Some(hook) = hook {
            hook(Some(output));
        }
    }

    /// Tells the output hook that the window is on none: its surface is gone, and the next show
    /// may map it on another output.
    pub(crate) fn output_forgotten(&self) {
        if self.told_output.borrow_mut().take().is_none() {
            return;
        }
        let hook = self.on_output.borrow().clone();
        if let Some(hook) = hook {
            hook(None);
        }
    }

    /// Tells the hook, if there is one, that the window has the keyboard or lost it.
    pub(crate) fn keyboard_changed(&self, has: bool) {
        self.has_keyboard.set(has);
        let hook = self.on_keyboard.borrow().clone();
        if let Some(hook) = hook {
            hook(has);
        }
    }

    pub(crate) fn add_after_next_frame(&self, hook: Box<dyn FnOnce()>) {
        self.after_next_frame.borrow_mut().push(hook);
    }

    pub(crate) fn has_keyboard(&self) -> bool {
        self.has_keyboard.get()
    }

    pub(crate) fn pointer(&self) -> Option<(f64, f64)> {
        self.pointer.get()
    }

    pub(crate) fn set_pointer(&self, pointer: Option<(f64, f64)>) {
        self.pointer.set(pointer);
    }

    pub(crate) fn touched(&self) -> bool {
        self.touched.get()
    }

    pub(crate) fn set_touched(&self, touched: bool) {
        self.touched.set(touched);
    }

    /// Whether a text field of the window has the focus (Slint's `text-input-focused`).
    pub(crate) fn text_input_focused(&self) -> bool {
        WindowInner::from_pub(&self.window).text_input_focused()
    }

    /// The kind of text field that has the window's focus; `None` while none has it.
    pub(crate) fn focused_field(&self) -> Option<InputKind> {
        self.text_input_focused().then(|| self.input_kind.get())
    }

    pub(crate) fn wants_redraw(&self) -> bool {
        self.redraw.get()
    }

    /// Whether the window draws with the software renderer, by choice or after a lost GPU context.
    pub(crate) fn is_software(&self) -> bool {
        self.drawing.software().is_some()
    }

    /// Drops everything the `FemtoVG` renderer cached (textures, glyph atlases, programs) and its
    /// canvas: they belonged to the lost context. Call it with no context current
    /// ([`crate::egl::EglContext::discard`]), so the deletions reach nothing.
    pub(crate) fn clear_gl(&self) {
        let Drawing::Gl { renderer, .. } = &self.drawing else {
            return;
        };
        // an error here changes nothing: the objects are gone with the context
        if let Err(error) = renderer.clear_graphics_context() {
            tracing::debug!(%error, "clearing the renderer of the lost context");
        }
    }

    /// Drops what the `FemtoVG` renderer holds on the GPU (textures, layers, shadows, glyph
    /// atlases) and its canvas, for as long as the window is hidden: a window that was shown once
    /// would otherwise keep all it drew. [`Self::restore_gl`] builds it again before the window
    /// next draws. Call it once the window's surface is gone, so that the context is current
    /// without one and the deletions reach the driver.
    pub(crate) fn release_gl(&self) {
        let Drawing::Gl { renderer, .. } = &self.drawing else {
            return;
        };
        if self.is_software() || self.released.get() {
            return;
        }
        // nothing was dropped when this fails, and the window keeps drawing with what it has
        if let Err(error) = renderer.clear_graphics_context() {
            tracing::debug!(%error, "releasing a hidden window's renderer");
            return;
        }
        self.released.set(true);
    }

    /// Builds what [`Self::release_gl`] dropped, as the window is shown again; draws in software
    /// from then on when that fails.
    pub(crate) fn restore_gl(&self) {
        if !self.released.replace(false) || self.is_software() {
            return;
        }
        if let Err(error) = self.rebuild_gl() {
            tracing::error!(%error, "rebuilding a shown window's renderer, drawing it in software");
            self.fall_back_to_software();
        }
    }

    /// Whether the renderer holds its GPU state: `false` while the window is hidden and released
    /// it, and under the software renderer.
    pub(crate) fn holds_gpu_state(&self) -> bool {
        matches!(self.drawing, Drawing::Gl { .. }) && !self.is_software() && !self.released.get()
    }

    /// Builds the `FemtoVG` renderer, cleared by [`Self::clear_gl`], on the platform's new EGL
    /// context, then asks for a frame. A window that released it while hidden waits for its next
    /// show instead ([`Self::restore_gl`]).
    ///
    /// # Errors
    ///
    /// When the new context can't be used; the window is then left for
    /// [`Self::fall_back_to_software`].
    pub(crate) fn rebuild_gl(&self) -> Result<(), PlatformError> {
        let Drawing::Gl { renderer, egl, .. } = &self.drawing else {
            return Ok(());
        };
        if self.released.get() {
            return Ok(());
        }
        // FemtoVG's context set-up unwraps what the driver answers, so a broken driver panics there
        catch_unwind(AssertUnwindSafe(|| {
            renderer.set_opengl_context(GlInterface(Rc::clone(egl)))
        }))
        .map_err(|_payload| {
            PlatformError::Other("the renderer panicked on the new context".into())
        })??;
        self.redraw.set(true);
        Ok(())
    }

    /// Draws with the software renderer from now on: the GPU context is gone for good. The
    /// window's surface, if it has one, gets `wl_shm` buffers at its next frame.
    pub(crate) fn fall_back_to_software(&self) {
        let Drawing::Gl {
            renderer,
            egl,
            software,
            ..
        } = &self.drawing
        else {
            return;
        };
        egl.detach();
        // the renderer's caches belong to the context that is gone; an error here changes nothing
        if let Err(error) = renderer.clear_graphics_context() {
            tracing::debug!(%error, "clearing the renderer of the lost context");
        }
        let fallback = software.get_or_init(|| Box::new(Software::new()));
        fallback.target.resize(self.size.get());
        if let Some(adapter) = self.this.upgrade() {
            let adapter: Rc<dyn WindowAdapter> = adapter;
            fallback.renderer.set_window_adapter(&adapter);
        }
        self.redraw.set(true);
    }

    /// Renders the window and commits `surface`; `Nothing` when no frame was committed, as at size
    /// 0, where nothing is drawn and so no frame callback comes. `shm` serves the software
    /// renderer's buffers.
    pub(crate) fn render(
        &self,
        surface: &WlSurface,
        shm: &Shm,
    ) -> Result<Committed, PlatformError> {
        self.redraw.set(false);
        let started = Instant::now();
        let committed = match (&self.drawing, self.drawing.software()) {
            (_, Some(Software { renderer, target })) => target
                .present(shm, surface, renderer)
                .map_err(|error| PlatformError::Other(error.to_string()))?,
            (Drawing::Gl { renderer, egl, .. }, None) => {
                egl.take_presented();
                renderer.render()?;
                if egl.take_presented() {
                    Committed::Changed
                } else {
                    Committed::Nothing
                }
            }
            (Drawing::Software(_), None) => Committed::Nothing,
        };
        if committed != Committed::Nothing {
            self.frames.record(started, started.elapsed());
            self.stamp_commit();
        }
        Ok(committed)
    }

    /// Notes the time of a frame's commit: the GL swap and the shm attach both commit inside
    /// the render call, so this is the nearest point after it that both renderers share.
    fn stamp_commit(&self) {
        let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let nanos = u64::try_from(now.tv_sec)
            .unwrap_or(0)
            .saturating_mul(1_000_000_000)
            .saturating_add(u64::try_from(now.tv_nsec).unwrap_or(0));
        self.last_frame_ns.set(Some(nanos));
        let size = self.size.get();
        tracing::info!(
            target: "atria_test",
            event = "frame_committed",
            window = self.config.borrow().namespace.as_str(),
            width = size.width,
            height = size.height,
        );
        if self.shown_frame_ns.get().is_none() {
            self.shown_frame_ns.set(Some(nanos));
            tracing::info!(
                target: "atria_test",
                event = "first_frame_after_show",
                window = self.config.borrow().namespace.as_str(),
            );
        }
        if self.first_frame.get().is_none() {
            self.first_frame.set(Some(Instant::now()));
            let hook = self.on_first_frame.borrow_mut().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        for hook in self.committed.take() {
            hook(Presentation::Presented);
        }
        self.run_frame_hooks();
    }

    /// Runs what awaits the next frame, and what the windows this one is a popup of await: a
    /// popup's frame is where its own content is read, which the window's hooks settle.
    fn run_frame_hooks(&self) {
        let hooks = std::mem::take(&mut *self.after_next_frame.borrow_mut());
        for hook in hooks {
            hook();
        }
        if let Some(owner) = self.popup.as_ref().and_then(Popup::owner) {
            owner.run_frame_hooks();
        }
    }

    /// Asks for a surface of the content's new preferred `size`, if it changed.
    fn fit(&self, size: LogicalSize) {
        let preferred = (ceil_u32(size.width), ceil_u32(size.height));
        if self.preferred.replace(preferred) != preferred {
            self.request(Request::Fit);
        }
    }

    fn request(&self, request: fn(Weak<Self>) -> Request) {
        self.shared
            .requests
            .borrow_mut()
            .push(request(Weak::clone(&self.this)));
    }
}

impl WindowAdapter for LayerWindow {
    fn window(&self) -> &slint::Window {
        &self.window
    }

    fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
        self.request(if visible {
            Request::Show
        } else {
            Request::Hide
        });
        Ok(())
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn request_redraw(&self) {
        self.redraw.set(true);
    }

    fn renderer(&self) -> &dyn Renderer {
        self.drawing.renderer()
    }

    fn update_window_properties(&self, properties: WindowProperties<'_>) {
        let constraints = properties.layout_constraints();
        let changed = self.properties.borrow_mut().update(toplevel::Properties {
            title: properties.title(),
            min: constraints.min,
            max: constraints.max,
        });
        self.fit(constraints.preferred);
        // a layer surface has no use for either
        if changed && self.toplevel.borrow().is_some() {
            self.request(Request::Fit);
        }
    }

    // Slint places a popup with these before showing it, and moves it with `set_position`; a
    // layer surface's place and size come from its config, its content and the compositor
    fn set_position(&self, position: WindowPosition) {
        let Some(popup) = &self.popup else { return };
        let position = match position {
            WindowPosition::Logical(position) => position,
            WindowPosition::Physical(position) => position.to_logical(self.window.scale_factor()),
        };
        let position = (round_i32(position.x), round_i32(position.y));
        if popup.position.replace(position) != position {
            self.request(Request::Move);
        }
    }

    fn set_size(&self, size: WindowSize) {
        if self.popup.is_none() {
            return;
        }
        let scale = self.window.scale_factor();
        let size = size.to_logical(scale);
        self.fit(size);
        let (width, height) = self.preferred.get();
        let scale = f64::from(scale);
        self.size.set(PhysicalSize::new(
            to_physical(width, scale),
            to_physical(height, scale),
        ));
        // the popup's content lays out at this size before its surface exists
        self.window.dispatch_event(WindowEvent::Resized { size });
    }

    fn internal(&self, _: InternalToken) -> Option<&dyn WindowAdapterInternal> {
        Some(self)
    }
}

// Slint's hooks for what its public adapter trait lacks; the defaults do what no hook does
impl WindowAdapterInternal for LayerWindow {
    // Slint looks up a popup's close policy in the popups of the window this returns
    fn get_parent(&self) -> Option<Rc<dyn WindowAdapter>> {
        let owner: Rc<dyn WindowAdapter> = self.popup.as_ref()?.owner()?;
        Some(owner)
    }

    fn create_child_window_adapter(&self, kind: WindowKind) -> Option<Rc<dyn WindowAdapter>> {
        // without xdg_wm_base, and on a lock surface, which can't have one, Slint draws the popup
        // inside this window
        if !self.shared.popups.get() || self.lock_output.borrow().is_some() {
            return None;
        }
        match Self::popup_of(self, matches!(kind, WindowKind::ToolTip)) {
            Ok(popup) => Some(popup),
            Err(error) => {
                tracing::error!(
                    error = &error as &dyn std::error::Error,
                    "creating a popup, drawing it inside its window"
                );
                None
            }
        }
    }

    // Slint tells when a text field gains or loses the focus: Enable, and Disable before it clears
    // `text-input-focused`, so the event loop reads the value after both
    fn input_method_request(&self, request: InputMethodRequest) {
        match request {
            InputMethodRequest::Enable(properties) => {
                self.input_kind.set(InputKind::of(properties.input_type));
                self.request(Request::Keyboard);
            }
            InputMethodRequest::Disable => self.request(Request::Keyboard),
            _ => {}
        }
    }

    // The drag is asked for here, inside the pointer's event, and carried out by the event loop
    // before the next one; `false` leaves it to Slint, which drags inside the window.
    fn start_drag(&self, request: &DragRequest) -> bool {
        tracing::info!(target: "atria_test", event = "drag_out_requested");
        let offer = Offer::of(request.data());
        let allowed = request.allowed_actions();
        let mut actions = DndAction::empty();
        actions.set(DndAction::Copy, allowed.copy);
        actions.set(DndAction::Move, allowed.move_);
        let drag_origins = self.shared.drag_origins.borrow();
        let origin = drag_origins.for_window(|window| window.ptr_eq(&self.this));
        let can_drag = self
            .shared
            .clipboard
            .borrow()
            .as_ref()
            .is_some_and(Clipboard::can_drag);
        let refusal = Refusal::first([
            (self.shared.lock.get().is_held(), Refusal::Locked),
            (self.shared.dragging.borrow().is_some(), Refusal::Busy),
            (!can_drag, Refusal::NoDevice),
            (offer.is_none(), Refusal::NoOffer),
            (actions.is_empty(), Refusal::NoActions),
            (origin.is_none(), Refusal::NoOrigin),
        ]);
        let (None, Some(offer), Some(origin)) = (refusal, offer, origin) else {
            tracing::debug!(?refusal, "a drag stays in the window");
            tracing::info!(target: "atria_test", event = "drag_out_refused", reason = refusal.map(|reason| format!("{reason:?}")));
            return false;
        };
        let Some(root) = self.this.upgrade().map(|window| window.root()) else {
            return false;
        };
        let offset = request.drag_image_offset();
        let drag = StartDrag {
            window: Weak::clone(&self.this),
            offer,
            actions,
            image: request.drag_image().clone(),
            image_offset: (offset.x, offset.y),
            origin: origin.clone(),
        };
        drop(drag_origins);
        *self.shared.dragging.borrow_mut() = Some(Rc::downgrade(&root));
        self.shared
            .requests
            .borrow_mut()
            .push(Request::StartDrag(Box::new(drag)));
        true
    }

    fn set_mouse_cursor(&self, cursor: MouseCursorInner) -> MouseCursorHandling {
        let cursor = Cursor::of(&cursor);
        if self.cursor.replace(cursor) != cursor {
            self.request(Request::Cursor);
        }
        MouseCursorHandling::Platform
    }
}
