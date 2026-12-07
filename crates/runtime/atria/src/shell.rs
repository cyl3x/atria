//! The shell: [`Shell::builder`] registers the services a config can use, and [`Shell::run`]
//! shows the config's windows until the shell quits.

use std::cell::RefCell;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use atria_core::Diagnostic;
use atria_core::definition::Service;
use atria_core::error_chain;
use atria_core::runtime::ServicesThread;
use atria_core::ui::Ui;
use atria_framework::{
    Changes, Settings, Surfaces, WatchPaths, Watcher, WindowKind, ipc as serving,
};
use atria_ipc as ipc;
use atria_protocols::InputMethodPolicy;
use atria_wayland::{Handle, LockState, Renderer, WaylandPlatform};
use i_slint_core::properties::ChangeTracker;
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::{debug, error, info, warn};

use crate::bridge::{Context, Kind, Window};
use crate::check::{self, Checked, Numbers};
use crate::commands::{Command, Commands, superseded};
use crate::config;
use crate::deferrals::Deferrals;
use crate::elements;
use crate::error_surface::{self, ErrorSurface};
use crate::library::{Library, RUNTIME_GLOBALS};
use crate::lints;
use crate::lock_keys;
use crate::reference::{self, Page};
use crate::registry::Registry;
use crate::services::{Activation, CALL_BOUND, Delivery, Held, Hold, Services, Use};
use crate::shared::{self, Shared};
use crate::watchdog::{self, Watchdog};
use crate::{heap, stats, ui};

/// What can go wrong building or running a [`Shell`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Neither `XDG_CONFIG_HOME` nor `HOME` is set, and the builder was given no config directory.
    #[error("no config directory: neither XDG_CONFIG_HOME nor HOME is set, and none was given")]
    NoConfigDir,
    /// A service's definition declares a name another one declares already.
    #[error("registering a service")]
    Duplicate(#[source] atria_core::runtime::Duplicate),
    /// The Wayland connection or the renderer couldn't be set up.
    #[error("starting the Wayland platform")]
    Platform(#[source] atria_wayland::Error),
    /// A Slint platform was installed already.
    #[error("installing the Wayland platform")]
    SetPlatform(#[source] slint::platform::SetPlatformError),
    /// The event loop failed.
    #[error("running the event loop")]
    EventLoop(#[source] slint::PlatformError),
    /// The event loop ended while the session was locked or being locked: the compositor keeps it
    /// locked with nothing to unlock it, so this is a failure, which a service manager that
    /// restarts on failure answers with a shell that locks again.
    #[error("stopped while the session is locked")]
    LockedAtExit,
    /// The thread the services run on couldn't be started.
    #[error("starting the services thread")]
    ServicesThread(#[source] atria_core::Error),
    /// The IPC server couldn't be started because another shell runs on this display.
    #[error("starting the IPC server")]
    Ipc(#[source] atria_framework::Error),
}

/// Builds a [`Shell`]; start with [`Shell::builder`], which registers the built-in services.
#[derive(Debug)]
pub struct ShellBuilder {
    registry: Registry,
    config: Option<PathBuf>,
    hot_reload: bool,
    started: Instant,
    problem: Option<Error>,
    commands: Commands,
    queue: UnboundedReceiver<Command>,
    /// The lock service's config, whose methods the settings give when the shell is built.
    lock: Option<atria_lock::LockConfig>,
    /// The drawing service's config, whose options the settings give at every load.
    sketch: Option<atria_sketch::SketchConfig>,
    /// The built-in protocols service's config, whose input method policy `input_method` sets.
    protocols: Option<atria_protocols::ProtocolsConfig>,
    /// The configs of the services that can serve `Compositor`, registered by `build`.
    compositor: CompositorServices,
    /// Whether `register_compositor` ran: a config given after it replaces the registered one.
    compositor_registered: bool,
    renderer: Renderer,
}

/// The services that can serve `Compositor`, which `build` registers once it knows which
/// session the configs make.
#[derive(Debug, Default)]
struct CompositorServices {
    hyprland: Option<atria_hyprland::HyprlandConfig>,
    niri: Option<atria_niri::NiriConfig>,
    sway: Option<atria_sway::SwayConfig>,
    protocols: Option<atria_protocols::ProtocolsConfig>,
}

/// Which service declares `Compositor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Serving {
    Hyprland,
    Niri,
    Sway,
    Protocols,
}

impl CompositorServices {
    /// Takes `config` when it is one of these services', as `service` and `replace` give it:
    /// `None` for another service's, `Some(Err)` with the service's name when `service` finds
    /// its slot filled already.
    fn take<C: Clone + 'static>(
        &mut self,
        config: &C,
        replacing: bool,
    ) -> Option<Result<(), &'static str>> {
        fn put<T: Clone>(
            slot: &mut Option<T>,
            config: &T,
            replacing: bool,
            name: &'static str,
        ) -> Result<(), &'static str> {
            if slot.is_some() && !replacing {
                return Err(name);
            }
            *slot = Some(config.clone());
            Ok(())
        }
        let any: &dyn std::any::Any = config;
        if let Some(config) = any.downcast_ref::<atria_hyprland::HyprlandConfig>() {
            Some(put(&mut self.hyprland, config, replacing, "hyprland"))
        } else if let Some(config) = any.downcast_ref::<atria_niri::NiriConfig>() {
            Some(put(&mut self.niri, config, replacing, "niri"))
        } else if let Some(config) = any.downcast_ref::<atria_sway::SwayConfig>() {
            Some(put(&mut self.sway, config, replacing, "sway"))
        } else if let Some(config) = any.downcast_ref::<atria_protocols::ProtocolsConfig>() {
            Some(put(&mut self.protocols, config, replacing, "protocols"))
        } else {
            None
        }
    }

    /// Hyprland's where its instance is live, else niri's where its socket is, else sway's where
    /// it has one, else the protocols'; sway's when none of the others is there either.
    fn serving(&self) -> Serving {
        if self
            .hyprland
            .as_ref()
            .is_some_and(atria_hyprland::HyprlandConfig::in_session)
        {
            Serving::Hyprland
        } else if self
            .niri
            .as_ref()
            .is_some_and(atria_niri::NiriConfig::in_session)
        {
            Serving::Niri
        } else if self
            .sway
            .as_ref()
            .is_some_and(atria_sway::SwayConfig::in_session)
        {
            Serving::Sway
        } else if self.protocols.is_some() {
            Serving::Protocols
        } else {
            Serving::Sway
        }
    }
}

impl ShellBuilder {
    /// Registers service `S` with `config`: a built-in or an outside crate's, through the same
    /// call. Its globals join the `@atria` library, each in its own file, so a config imports a
    /// global from `@atria/<global>.slint`. It runs while a loaded window references one of its
    /// globals; each start gets a copy of `config`.
    ///
    /// A service whose definition declares a name another already declares makes
    /// [`build`](Self::build) fail.
    #[must_use]
    pub fn service<S: Service>(mut self, config: S::Config) -> Self
    where
        S::Config: Clone,
    {
        match self.compositor.take(&config, false) {
            Some(Ok(())) => return self,
            Some(Err(name)) => {
                self.problem
                    .get_or_insert(Error::Duplicate(atria_core::runtime::Duplicate {
                        name: name.to_owned(),
                        first: name,
                        second: name,
                    }));
                return self;
            }
            None => {}
        }
        if let Err(problem) = self.registry.add::<S>(config) {
            self.problem.get_or_insert(Error::Duplicate(problem));
        }
        self
    }

    /// Registers service `S` with `config` in place of the built-in one of the same name, which
    /// keeps its place: for a shell that swaps a built-in service's backends for its own, as a
    /// test does. Whoever calls this decides what the service reaches: it's code in your binary,
    /// never read from the config or the environment. A service that isn't registered is added,
    /// as [`service`](Self::service) does.
    #[must_use]
    pub fn replace<S: Service>(mut self, config: S::Config) -> Self
    where
        S::Config: Clone,
    {
        if !self.compositor_registered && self.compositor.take(&config, true).is_some() {
            return self;
        }
        if let Err(problem) = self.registry.replace::<S>(config) {
            self.problem.get_or_insert(Error::Duplicate(problem));
        }
        self
    }

    /// Registers the lock service; [`build`](Self::build) reads its methods from the `atria.lock`
    /// table of `settings.toml`.
    #[must_use]
    fn lock(mut self, ui: Ui, started: Instant) -> Self {
        let marker = atria_core::runtime_dir::display_dir_from_env().map(|dir| dir.join("locked"));
        let config = atria_lock::LockConfig::system(ui, marker, started);
        self.lock = Some(config.clone());
        self.service::<atria_lock::Lock>(config)
    }

    /// Registers the drawing service, whose options every load of the settings sets.
    #[must_use]
    fn sketch(mut self, ui: Ui) -> Self {
        let config = atria_sketch::SketchConfig::system(ui);
        self.sketch = Some(config.clone());
        self.service::<atria_sketch::Sketch>(config)
    }

    /// Gives the services that can serve `Compositor` their configs: the three compositors' and
    /// the protocols', whose config is kept for [`input_method`](Self::input_method). `build`
    /// registers them, and only one declares `Compositor`: see [`CompositorServices::serving`].
    /// The others keep their own global (`Hyprland`, `Niri`, `Sway`), so a config that imports
    /// one compiles on every session.
    #[must_use]
    fn compositor(
        mut self,
        hyprland: atria_hyprland::HyprlandConfig,
        niri: atria_niri::NiriConfig,
        sway: atria_sway::SwayConfig,
        protocols: atria_protocols::ProtocolsConfig,
    ) -> Self {
        self.protocols = Some(protocols.clone());
        self.compositor = CompositorServices {
            hyprland: Some(hyprland),
            niri: Some(niri),
            sway: Some(sway),
            protocols: Some(protocols),
        };
        self
    }

    /// Registers the services of `compositor`, the one that serves the session with
    /// `Compositor`.
    fn register_compositor(&mut self) {
        self.compositor_registered = true;
        let services = std::mem::take(&mut self.compositor);
        let serving = services.serving();
        let alone = |definition: atria_core::definition::Definition| {
            definition.without_global("Compositor")
        };
        let mut results = Vec::new();
        if let Some(config) = services.hyprland {
            let definition = atria_hyprland::Hyprland::definition();
            results.push(if serving == Serving::Hyprland {
                self.registry.add::<atria_hyprland::Hyprland>(config)
            } else {
                self.registry
                    .add_with::<atria_hyprland::Hyprland>(config, alone(definition))
            });
        }
        if let Some(config) = services.niri {
            let definition = atria_niri::Niri::definition();
            results.push(if serving == Serving::Niri {
                self.registry.add::<atria_niri::Niri>(config)
            } else {
                self.registry
                    .add_with::<atria_niri::Niri>(config, alone(definition))
            });
        }
        if let Some(config) = services.sway {
            let definition = atria_sway::Sway::definition();
            results.push(if serving == Serving::Sway {
                self.registry.add::<atria_sway::Sway>(config)
            } else {
                self.registry
                    .add_with::<atria_sway::Sway>(config, alone(definition))
            });
        }
        if let Some(config) = services.protocols {
            let mut definition = atria_protocols::Protocols::definition();
            results.push(if serving == Serving::Protocols {
                // the protocols stay unbound until a window reads one of their globals: serving
                // `Compositor` doesn't keep them connected
                for global in &mut definition.globals {
                    if global.name == "Compositor" {
                        global.needed = atria_core::definition::Needed::ByReference;
                    }
                }
                self.registry
                    .add_with::<atria_protocols::Protocols>(config, definition)
            } else {
                self.registry
                    .add_with::<atria_protocols::Protocols>(config, alone(definition))
            });
        }
        if let Some(problem) = results.into_iter().find_map(Result::err) {
            self.problem.get_or_insert(Error::Duplicate(problem));
        }
    }

    /// The capability that reaches the UI thread's platform (the session lock, presentation),
    /// for the config of a service that needs it.
    #[must_use]
    pub fn ui(&self) -> Ui {
        ui::capability(&self.commands)
    }

    /// Every file of the `@atria` library as (path relative to its root, source), the generated
    /// `lib.slint` and `lists.slint` among them: what an editor's language server needs on disk.
    #[must_use]
    pub fn library_files(&mut self) -> Vec<(String, String)> {
        self.register_compositor();
        reference::library_files(&self.registry.library())
    }

    /// The generated reference of the `@atria` library these services make: a page for each
    /// global, struct, enum and component, the page of events, and the index. With `examples`, the
    /// path of the `examples` directory, a global's page also names the configs there that import
    /// it and links the pages of `docs/guide/how-to` beside it that reference it.
    #[must_use]
    pub fn library_reference(&mut self, examples: Option<&Path>) -> Vec<Page> {
        self.register_compositor();
        let library = self.registry.library();
        let examples_dir = examples;
        let examples = examples_dir
            .map(|root| reference::examples_of(root, &library))
            .unwrap_or_default();
        let how_tos = examples_dir
            .and_then(Path::parent)
            .map(|root| reference::how_tos_of(&root.join("docs/guide/how-to")))
            .unwrap_or_default();
        let files = reference::library_files(&library);
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, source)| (path.as_str(), source.as_str()))
            .collect();
        reference::pages(&files, &examples, &how_tos)
    }

    /// Reads the config from `dir`, which holds `shell.slint`, instead of from
    /// `$XDG_CONFIG_HOME/atria` or `~/.config/atria`.
    #[must_use]
    pub fn config_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.config = Some(dir.into());
        self
    }

    /// Watches the config directory and `settings.toml` and reloads when they change. Off by
    /// default: the watch costs an inotify descriptor, and without it a reload comes from
    /// `atria msg reload` only.
    #[must_use]
    pub fn hot_reload(mut self, hot: bool) -> Self {
        self.hot_reload = hot;
        self
    }

    /// How the windows draw; software by default. The lints follow it.
    #[must_use]
    pub fn renderer(mut self, renderer: Renderer) -> Self {
        self.renderer = renderer;
        self
    }

    /// Whether the shell may type into other clients' text fields; off by default. It sets the
    /// policy of the built-in protocols service, whatever the order of calls; a config given to
    /// [`replace`](Self::replace) keeps its own.
    #[must_use]
    pub fn input_method(self, policy: InputMethodPolicy) -> Self {
        if let Some(protocols) = &self.protocols {
            protocols.set_input_method(policy);
        }
        self
    }

    /// Builds the shell.
    ///
    /// # Errors
    ///
    /// [`Error::Duplicate`], when a registered service declares a name another already declares
    /// ([`service`](Self::service)).
    pub fn build(mut self) -> Result<Shell, Error> {
        self.register_compositor();
        if let Some(lock) = &self.lock {
            lock.set_methods(lock_methods(self.config.as_deref()));
        }
        match self.problem {
            Some(problem) => Err(problem),
            None => Ok(Shell {
                registry: Rc::new(self.registry),
                config: self.config,
                hot_reload: self.hot_reload,
                started: self.started,
                commands: self.commands,
                queue: self.queue,
                renderer: self.renderer,
                sketch: self.sketch,
            }),
        }
    }
}

/// A shell: the services a config can use and where its config is. Run it with [`run`](Self::run)
/// from `main`, on the main thread.
#[derive(Debug)]
pub struct Shell {
    pub(crate) registry: Rc<Registry>,
    config: Option<PathBuf>,
    hot_reload: bool,
    started: Instant,
    commands: Commands,
    queue: UnboundedReceiver<Command>,
    renderer: Renderer,
    sketch: Option<atria_sketch::SketchConfig>,
}

impl Shell {
    /// A builder with the built-in services registered. Its creation counts as the start of the
    /// process in the shell's startup log lines, so call it first thing in `main`.
    #[must_use]
    pub fn builder() -> ShellBuilder {
        let builder = Self::bare();
        let started = builder.started;
        let ui = builder.ui();
        builder
            .service::<atria_appearance::Appearance>(atria_appearance::Backends::session())
            .service::<atria_applications::Applications>(
                atria_applications::ApplicationsConfig::system(),
            )
            .service::<atria_audio::Audio>(atria_audio::AudioConfig::system())
            .service::<atria_backlight::Backlight>(atria_backlight::Backends::system())
            .service::<atria_bluetooth::Bluetooth>(atria_bluetooth::BluetoothConfig::new(
                atria_bluetooth::Backends::system(),
            ))
            .service::<atria_calculator::Calculator>(atria_calculator::Backends::system())
            .service::<atria_clock::Clock>(())
            .service::<atria_greetd::Greetd>(atria_greetd::GreetdConfig::system(ui.clone()))
            .service::<atria_icons::Icons>(atria_icons::IconsConfig::system())
            .service::<atria_idle::Idle>(
                atria_idle::IdleConfig::new(atria_idle::Backends::system()),
            )
            .lock(ui.clone(), started)
            .service::<atria_media::Media>(atria_media::Backends::session())
            .service::<atria_network::Network>(atria_network::NetworkConfig::new(
                atria_network::Backends::system(),
            ))
            .service::<atria_notifications::Notifications>(
                atria_notifications::NotificationsConfig::system(),
            )
            .service::<atria_pad::Pad>(atria_pad::PadConfig::system(ui.clone()))
            .service::<atria_pinentry::Pinentry>(atria_pinentry::PinentryConfig::system(ui.clone()))
            .service::<atria_polkit::Polkit>(atria_polkit::PolkitConfig::system(ui.clone()))
            .service::<atria_power::Power>(atria_power::Backends::system())
            .service::<atria_session::Session>(atria_session::Backends::system())
            .sketch(ui.clone())
            .service::<atria_shapes::Shapes>(())
            .service::<atria_sources::Exec>(atria_sources::ExecConfig::user())
            .service::<atria_sources::Sources>(())
            .service::<atria_strings::Strings>(())
            .service::<atria_sources::User>(atria_sources::UserConfig::system())
            .service::<atria_system::System>(atria_system::Backends::system())
            .service::<atria_tray::Tray>(atria_tray::TrayConfig::system())
            .compositor(
                atria_hyprland::HyprlandConfig::system(ui.clone()),
                atria_niri::NiriConfig::system(),
                atria_sway::SwayConfig::system(ui),
                atria_protocols::ProtocolsConfig::system(),
            )
    }

    /// A builder without services.
    fn bare() -> ShellBuilder {
        let (commands, queue) = Commands::new();
        ShellBuilder {
            registry: Registry::default(),
            config: None,
            hot_reload: false,
            started: Instant::now(),
            problem: None,
            commands,
            queue,
            lock: None,
            sketch: None,
            protocols: None,
            compositor: CompositorServices::default(),
            compositor_registered: false,
            renderer: Renderer::default(),
        }
    }

    /// Shows the config's windows and runs until `atria msg quit`, SIGTERM or SIGINT. `msg quit`
    /// is refused while the session is locked; the signals end the shell, which then fails with
    /// [`Error::LockedAtExit`]. Installs the Wayland platform: call it once, on the main thread,
    /// and install a log subscriber before it to get the log lines.
    ///
    /// # Errors
    ///
    /// [`Error::NoConfigDir`], [`Error::Platform`], [`Error::SetPlatform`],
    /// [`Error::ServicesThread`], [`Error::Ipc`] (another shell runs on this display),
    /// [`Error::EventLoop`], and [`Error::LockedAtExit`].
    pub fn run(self) -> Result<(), Error> {
        run(self)
    }

    /// Loads the config without a display, services, or IPC, and reports what the runtime would
    /// have logged or shown as an error, then its lints: pitfalls that compile and run but cost
    /// wakeups or behave wrongly. The lints compile the config a second time; a config that
    /// doesn't compile has none. Installs a Slint platform that renders nothing, so it can't run
    /// in a process that [`run`](Self::run)s.
    ///
    /// # Errors
    ///
    /// [`Error::NoConfigDir`], when there's no directory to look at. Problems with the config are
    /// the [`Checked`] report's.
    pub fn check(&self) -> Result<Checked, Error> {
        self.checked(Numbers::Skip)
    }

    /// [`check`](Self::check), and when the config compiles, its numbers in
    /// [`Checked::measured`].
    ///
    /// # Errors
    ///
    /// As [`check`](Self::check).
    pub fn check_with_stats(&self) -> Result<Checked, Error> {
        self.checked(Numbers::Measure)
    }

    fn checked(&self, numbers: Numbers) -> Result<Checked, Error> {
        let mut checked = check::run(&self.registry, &self.dir()?, numbers);
        checked
            .diagnostics
            .extend(self.lint_for(self.renderer == Renderer::Gpu)?);
        Ok(checked)
    }

    /// The lints of the config for the GPU renderer or the software one.
    pub(crate) fn lint_for(&self, gpu: bool) -> Result<Vec<Diagnostic>, Error> {
        let library = Rc::new(self.registry.library());
        Ok(lints::run(
            &library,
            self.registry.definitions(),
            self.registry.tables(),
            &self.dir()?,
            gpu,
        ))
    }

    /// The config directory: the one given, or the default; absolute and without `.` and `..`,
    /// as the compiler names the files under it.
    fn dir(&self) -> Result<PathBuf, Error> {
        let dir = match &self.config {
            Some(dir) => dir.clone(),
            None => default_dir()?,
        };
        let absolute = std::path::absolute(&dir).unwrap_or(dir);
        Ok(i_slint_compiler::source_path::clean_path(&absolute))
    }
}

/// The lock's authentication methods from the `atria.lock` table of `settings.toml` in `dir` (the
/// default config directory without one). A table that isn't valid, or a file that can't be read,
/// leaves the default: one typed password method. The reasons are logged here for the table, and
/// where the settings are loaded for the file.
fn lock_methods(dir: Option<&Path>) -> Vec<atria_lock::MethodSpec> {
    let default = || vec![atria_lock::MethodSpec::password()];
    let Some(dir) = dir.map(Path::to_path_buf).or_else(|| default_dir().ok()) else {
        return default();
    };
    let Ok(settings) = Settings::load(&dir.join("settings.toml")) else {
        return default();
    };
    atria_lock::methods::from_settings(settings.runtime("lock")).unwrap_or_else(|reason| {
        error!(
            reason,
            "the `atria.lock` table of settings.toml isn't valid: the lock has the password method only"
        );
        default()
    })
}

/// The drawing options from the `atria.sketch` table of the settings; the defaults for a table
/// that is missing or isn't one. The values that don't fit are logged by the reader.
fn sketch_options(settings: &Settings) -> atria_sketch::Options {
    match settings.runtime("sketch") {
        Some(toml::Value::Table(table)) => atria_sketch::Options::from_settings(table),
        Some(_) => {
            tracing::warn!("`atria.sketch` of settings.toml isn't a table; the defaults stay");
            atria_sketch::Options::default()
        }
        None => atria_sketch::Options::default(),
    }
}

/// `$XDG_CONFIG_HOME/atria`, or `~/.config/atria`.
fn default_dir() -> Result<PathBuf, Error> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or(Error::NoConfigDir)?;
    Ok(config_home.join("atria"))
}

/// The handler of a controller's key, which a window that doesn't take it gets as a key.
const PAD_KEY: &str = "pad-key-pressed";

/// How long a reload holds the demand from before the swap when its new windows don't draw.
const SETTLE_LIMIT: Duration = Duration::from_secs(1);

/// Activation tokens from the Wayland platform.
struct Tokens(Handle);

impl Activation for Tokens {
    fn request(&self, window: &slint::Window, done: Box<dyn FnOnce(Option<String>)>) {
        self.0.request_activation_token(window, done);
    }
}

fn run(shell: Shell) -> Result<(), Error> {
    let dir = shell.dir()?;
    let Shell {
        registry,
        hot_reload,
        started,
        commands,
        queue,
        renderer,
        sketch,
        ..
    } = shell;
    let platform = WaylandPlatform::new(renderer).map_err(Error::Platform)?;
    let handle = platform.handle();
    slint::platform::set_platform(Box::new(platform)).map_err(Error::SetPlatform)?;
    let thread = ServicesThread::start().map_err(Error::ServicesThread)?;
    let end = tokio_util::sync::CancellationToken::new();
    // before any window: a second instance on this display stops here
    let (ipc_requests, ipc_incoming) = tokio::sync::mpsc::channel(16);
    start_ipc(thread.runtime(), end.child_token(), ipc_requests)?;
    quit_on_signals(thread.runtime(), end.child_token());
    lock_keys::start(thread.runtime(), end.child_token(), commands.clone());

    let paths = WatchPaths {
        settings: dir.join("settings.toml"),
        config: dir,
    };
    let library = Rc::new(registry.library());
    let services = Services::new(Rc::clone(&registry), thread.services(), commands.clone());
    services.set_activation(Rc::new(Tokens(handle.clone())));
    let runtime = Rc::new(RefCell::new(Runtime {
        surfaces: new_surfaces(&handle, started, &commands),
        paths: paths.clone(),
        sketch,
        platform: handle.clone(),
        commands: commands.clone(),
        services,
        library,
        loaded: false,
        deferred: None,
        error: None,
        hot_reload,
        started,
        tasks: thread.runtime().clone(),
        config_stats: ipc::Config::default(),
        deferrals: Deferrals::default(),
        watchdog: Rc::new(Watchdog::from_env(thread.runtime().clone())),
        shared: Shared::new(shared::default_file(), thread.runtime().clone()),
        testing: elements::testing_requested(),
        focused_output: RefCell::new(None),
        settling: None,
    }));
    {
        let mut runtime = runtime.borrow_mut();
        // failures are logged; at startup there's nobody else to tell
        let _logged = runtime.load_settings(true);
        let _logged = runtime.load();
    }
    if hot_reload {
        watch(thread.runtime(), end.child_token(), paths, commands);
    }
    handle_commands(queue, Rc::downgrade(&runtime));
    handle_ipc(ipc_incoming, Rc::downgrade(&runtime));
    follow_platform(&handle, &runtime);
    watchdog::reset_restarts_when_stable();
    let ran = slint::run_event_loop_until_quit().map_err(Error::EventLoop);
    let locked = handle.lock_state().is_held();
    runtime.borrow().shared.flush();
    // the windows go before the services they show; the callbacks hold the runtime weakly
    drop(runtime);
    end.cancel();
    thread.stop();
    info!("stopped");
    if locked && ran.is_ok() {
        // a clean exit isn't restarted by systemd (`Restart=on-failure`), and the lock stays on
        // with nothing to unlock it until something takes the abandoned lock over
        warn!(
            "stopped while the session is locked: exiting with a failure, so that a restart locks again"
        );
        return Err(Error::LockedAtExit);
    }
    ran
}

/// Starts the IPC server. Only another shell on the display is an error; any other failure is
/// logged and the shell runs without IPC.
fn start_ipc(
    runtime: &tokio::runtime::Handle,
    token: tokio_util::sync::CancellationToken,
    requests: tokio::sync::mpsc::Sender<serving::Incoming>,
) -> Result<(), Error> {
    match serving::start(runtime, token, requests) {
        Ok(()) => Ok(()),
        Err(error @ atria_framework::Error::AlreadyRunning { .. }) => Err(Error::Ipc(error)),
        Err(error) => {
            error!(
                error = error_chain(&error),
                "no IPC: atria msg can't reach this instance"
            );
            Ok(())
        }
    }
}

/// Ends the event loop on SIGTERM or SIGINT, from the services thread.
fn quit_on_signals(runtime: &tokio::runtime::Handle, token: tokio_util::sync::CancellationToken) {
    use tokio::signal::unix::{SignalKind, signal};
    let _context = runtime.enter();
    let (mut terminate, mut interrupt) = match (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) {
        (Ok(terminate), Ok(interrupt)) => (terminate, interrupt),
        (Err(error), _) | (_, Err(error)) => {
            error!(
                error = &error as &dyn std::error::Error,
                "no signal handling: SIGTERM kills"
            );
            return;
        }
    };
    runtime.spawn(async move {
        tokio::select! {
            _ = terminate.recv() => info!("SIGTERM, stopping"),
            _ = interrupt.recv() => info!("SIGINT, stopping"),
            () = token.cancelled() => return,
        }
        if let Err(error) = slint::quit_event_loop() {
            error!(
                error = &error as &dyn std::error::Error,
                "ending the event loop"
            );
        }
    });
}

/// The windows' home: what every new window is prepared with, and the wakes of lingering and
/// revealed windows.
fn new_surfaces(handle: &Handle, started: Instant, commands: &Commands) -> Surfaces {
    let mut surfaces = Surfaces::new(handle.clone(), started);
    surfaces.set_linger_wake({
        let commands = commands.clone();
        move || commands.send(Command::LingerEnded)
    });
    surfaces.set_reveal_wake({
        let commands = commands.clone();
        move |namespace, output| commands.send(Command::Show(namespace, output))
    });
    surfaces.set_prepare({
        let platform = handle.clone();
        let commands = commands.clone();
        move |window| {
            if let Some(window) = window.as_any().downcast_ref::<Window>() {
                window.connect_escape_hides(&platform, &commands);
                window.connect_key_navigation(&platform);
                window.connect_keyboard(&platform);
                window.connect_pointer_over(&platform);
                window.connect_pointer_scroll(&platform);
                window.connect_areas(&platform);
                window.connect_output(&platform);
                let platform = platform.clone();
                window.connect_frames(
                    move |window, hook| {
                        if let Err(error) = platform.after_next_frame(window, hook) {
                            debug!(
                                error = &error as &dyn std::error::Error,
                                "no frame to await in this window"
                            );
                        }
                    },
                    slint::Window::request_redraw,
                );
            }
        }
    });
    surfaces
}

/// Follows what the platform reports: outputs, their power, the lock, the keyboard's locks.
fn follow_platform(handle: &Handle, runtime: &Rc<RefCell<Runtime>>) {
    handle.on_outputs_changed({
        let runtime = Rc::downgrade(runtime);
        move || {
            if let Some(runtime) = runtime.upgrade() {
                runtime.borrow_mut().surfaces.outputs_changed();
            }
        }
    });
    // sway sends no event when a layer surface's exclusive zone changes the workspaces' rectangles
    handle.on_exclusive_zones_applied({
        let runtime = Rc::downgrade(runtime);
        move || {
            if let Some(runtime) = runtime.upgrade() {
                // without sway's service there is nothing to read again
                drop(
                    runtime
                        .borrow()
                        .services
                        .send_internal("Sway", "zones-applied", &[]),
                );
            }
        }
    });
    handle.on_powered_off_changed({
        let runtime = Rc::downgrade(runtime);
        let platform = handle.clone();
        move || {
            if let Some(runtime) = runtime.upgrade() {
                let powered_off = platform.powered_off_outputs();
                runtime.borrow_mut().surfaces.set_powered_off(powered_off);
            }
        }
    });
    handle.watch_lock({
        let runtime = Rc::downgrade(runtime);
        move |_| {
            let Some(runtime) = runtime.upgrade() else {
                return ControlFlow::Break(());
            };
            runtime.borrow_mut().surfaces.lock_changed();
            ControlFlow::Continue(())
        }
    });
    handle.on_locks_changed({
        let runtime = Rc::downgrade(runtime);
        move || {
            if let Some(runtime) = runtime.upgrade() {
                runtime.borrow().surfaces.keyboard_changed();
            }
        }
    });
}

/// Watches the config and settings on the services thread and queues their changes.
/// Without a watcher nothing reloads on its own; the shell keeps running.
fn watch(
    runtime: &tokio::runtime::Handle,
    token: tokio_util::sync::CancellationToken,
    paths: WatchPaths,
    commands: Commands,
) {
    runtime.spawn(async move {
        let watched = match Watcher::new(paths).await {
            Ok(watcher) => {
                watcher
                    .run(token, move |changes| {
                        commands.send(Command::Reload(changes));
                    })
                    .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = watched {
            error!(
                error = error_chain(&error),
                "not watching the config: changes need `atria msg reload`"
            );
        }
    });
}

/// Handles the queued commands on the UI thread, one at a time, outside any other borrow of the
/// runtime: a command can come from the config's own code, which runs while the runtime works.
fn handle_commands(mut queue: UnboundedReceiver<Command>, runtime: Weak<RefCell<Runtime>>) {
    let spawned = slint::spawn_local(async move {
        let mut batch = Vec::new();
        // what is queued now is one batch: after a stall, a service's newest change applies
        while queue.recv_many(&mut batch, usize::MAX).await > 0 {
            let Some(runtime) = runtime.upgrade() else {
                return;
            };
            let superseded = superseded(&batch);
            for (command, superseded) in batch.drain(..).zip(superseded) {
                if superseded {
                    continue;
                }
                match command {
                    // a binding's call holds the hidden windows it reaches, as a socket's does
                    Command::Request(request @ ipc::Request::Call { .. }) => {
                        call(&runtime, request, |runtime, request| {
                            if let Some(runtime) = runtime {
                                runtime.borrow_mut().handle(Command::Request(request));
                            }
                        });
                    }
                    command => runtime.borrow_mut().handle(command),
                }
            }
        }
    });
    if let Err(error) = spawned {
        error!(
            error = error_chain(&error),
            "not handling commands: no reload, no hidden windows"
        );
    }
}

/// Answers IPC requests on the UI thread, one at a time.
fn handle_ipc(
    mut incoming: tokio::sync::mpsc::Receiver<serving::Incoming>,
    weak: Weak<RefCell<Runtime>>,
) {
    let spawned = slint::spawn_local(async move {
        while let Some(serving::Incoming { request, reply }) = incoming.recv().await {
            let Some(runtime) = weak.upgrade() else {
                return;
            };
            match request {
                ipc::Request::Stats => {
                    // its own task, holding the runtime only while it reads: a strong handle
                    // kept across the await would keep the runtime from dropping at shutdown
                    let weak = Weak::clone(&weak);
                    let answered = slint::spawn_local(async move {
                        reply.send(stats_response(weak).await);
                    });
                    if let Err(error) = answered {
                        error!(error = error_chain(&error), "not answering stats");
                    }
                    continue;
                }
                ipc::Request::Call { .. } => call(&runtime, request, |runtime, request| {
                    if let Some(runtime) = runtime {
                        answer(runtime, request, reply);
                    } else {
                        reply.send(
                            ipc::Refusal::new(ipc::ErrorCode::Stopping, "the shell is stopping")
                                .into(),
                        );
                    }
                }),
                request => {
                    let response = runtime.borrow_mut().request(request);
                    reply.send(response);
                }
            }
            runtime.borrow().after_command();
        }
    });
    if let Err(error) = spawned {
        error!(error = error_chain(&error), "not answering IPC requests");
    }
}

/// Runs a call's handlers with `run`, from the socket or a binding. A call that reaches a hidden
/// window first holds the window's reads and waits until the services whose demand that changed
/// have delivered, up to [`CALL_BOUND`]: the handler reads what no counting window keeps current.
/// A call that reaches shown windows only runs at once. `run` gets no runtime when the shell
/// stopped meanwhile.
fn call(
    runtime: &Rc<RefCell<Runtime>>,
    request: ipc::Request,
    run: impl FnOnce(Option<&Rc<RefCell<Runtime>>>, ipc::Request) + 'static,
) {
    let Some(mut hold) = runtime.borrow().hold_for(&request) else {
        run(Some(runtime), request);
        return;
    };
    if hold.waits.is_empty() {
        run(Some(runtime), request);
        runtime.borrow().services.release_after_commands(hold);
        return;
    }
    let weak = Rc::downgrade(runtime);
    let spawned = slint::spawn_local(async move {
        let served = hold.delivered(CALL_BOUND).await;
        // looked up again: a reload meanwhile has the call land in its windows
        let Some(runtime) = weak.upgrade() else {
            run(None, request);
            return;
        };
        runtime.borrow().services.show_latest(&served);
        run(Some(&runtime), request);
        // after the commands the handler queued: a handler that shows its window finds it
        // counting then
        runtime.borrow().services.release_after_commands(hold);
    });
    if let Err(error) = spawned {
        error!(
            error = error_chain(&error),
            "not waiting for a hidden window's services"
        );
    }
}

/// Runs a handler for the socket and answers, or, when the handler deferred the call
/// (`Ipc.defer`), hands the way back to the client to the deferral: the answer comes from a later
/// event, and the client leaving ends it. The first deferring window's call counts.
fn answer(runtime: &Rc<RefCell<Runtime>>, request: ipc::Request, reply: serving::Reply) {
    let deferrals = runtime.borrow().deferrals.clone();
    deferrals.arm();
    let response = runtime.borrow_mut().request(request);
    let deferred = deferrals.take();
    let (Some((&id, others)), ipc::Response::Ok { .. }) = (deferred.split_first(), &response)
    else {
        for id in deferred {
            deferrals.forget(id);
        }
        reply.send(response);
        return;
    };
    for &other in others {
        deferrals.forget(other);
    }
    let (pending, gone) = reply.defer();
    deferrals.attach(id, pending);
    let spawned = slint::spawn_local(async move {
        gone.wait().await;
        deferrals.forget(id);
    });
    if let Err(error) = spawned {
        error!(
            error = error_chain(&error),
            "not noticing a client that leaves a deferred call"
        );
    }
}

/// The answer to a `stats` request: the process numbers are read on the services runtime's
/// blocking pool, as a job of their own, so the UI thread doesn't wait for `/proc`.
async fn stats_response(runtime: Weak<RefCell<Runtime>>) -> ipc::Response {
    let Some(runtime) = runtime.upgrade() else {
        return ipc::Refusal::new(ipc::ErrorCode::Stopping, "the shell is stopping").into();
    };
    let (job, mut stats) = {
        let runtime = runtime.borrow();
        let started = runtime.started;
        (
            atria_core::spawn_blocking_as(&runtime.tasks, "stats", move || {
                (stats::procfs::process(started), stats::helpers())
            }),
            runtime.stats(),
        )
    };
    drop(runtime);
    (stats.process, stats.helpers) = job.await.unwrap_or_default();
    ipc::Response::stats(stats)
}

/// Why `quit` is refused: a clean exit isn't restarted by systemd, and a locked session stays
/// locked without a shell to unlock it. `None` when the session isn't locked.
fn quit_refusal(lock: LockState) -> Option<ipc::Refusal> {
    lock.is_held().then(|| {
        ipc::Refusal::new(
            ipc::ErrorCode::Refused,
            "the session is locked: quitting would leave it locked with nothing to unlock it",
        )
        .hint("unlock the session first")
        .hint("`systemctl --user stop atria` stops the shell regardless")
    })
}

/// What runs on the UI thread: the config's windows and the services they show, or its errors.
struct Runtime {
    paths: WatchPaths,
    /// The drawing service's config, which every load of the settings gives its options.
    sketch: Option<atria_sketch::SketchConfig>,
    surfaces: Surfaces,
    platform: Handle,
    commands: Commands,
    services: Services,
    library: Rc<Library>,
    loaded: bool,
    /// The windows of the config's first load that wait for the first frame to be compiled.
    deferred: Option<Deferred>,
    /// Shown while no version of the config has loaded.
    error: Option<ErrorSurface>,
    /// Whether a save of the config reloads it, which the error window says.
    hot_reload: bool,
    /// When the process started.
    started: Instant,
    /// The services runtime, whose blocking pool reads `/proc` for `stats`.
    tasks: tokio::runtime::Handle,
    /// What the last load cost, recorded when it ran.
    config_stats: ipc::Config,
    /// The IPC calls whose handlers answer later.
    deferrals: Deferrals,
    /// Armed while locked once the lock service asks.
    watchdog: Rc<Watchdog>,
    /// The config's `State` and `Saved`, kept across reloads.
    shared: Shared,
    /// Whether element queries and taps are answered (`ATRIA_TEST_MODE=1`).
    testing: bool,
    /// The output the windows' `Screen.focused` were last set for.
    focused_output: RefCell<Option<String>>,
    /// The freeze of the latest reload whose windows have not settled; `Shell.reload()` is
    /// dropped meanwhile.
    settling: Option<u64>,
}

/// What is left of the first load once the first frame is out.
struct Deferred {
    /// The export statements of the compile ([`config::Startup::deferred`]).
    exports: String,
    /// What the first compile warned about, so the second doesn't say it again.
    warned: Vec<String>,
}

/// How long the windows of a first load wait for the first frame before the rest compiles.
const FIRST_FRAME_LIMIT: Duration = Duration::from_secs(1);

impl Runtime {
    /// Handles one command, then runs the `changed` handlers it set off (queued, they would see
    /// only the last value of a burst) and walks the `Logic` windows.
    fn handle(&mut self, command: Command) {
        // what a person or the config does may need a window that waits: it compiles first
        if !matches!(
            command,
            Command::Service { .. }
                | Command::Attempts(_)
                | Command::Ui(_)
                | Command::KeyLocks(_)
                | Command::Thaw(_)
                | Command::Walk
                | Command::Release(_)
                | Command::PlacementChanged
                | Command::Reload(_)
                | Command::ReloadAsked
        ) {
            self.finish_load();
        }
        match command {
            Command::Reload(changes) => {
                // logged; a file change has nobody to answer
                let _logged = self.reload(changes);
            }
            Command::ReloadAsked => {
                if self.settling.is_some() {
                    warn!(
                        "Shell.reload() dropped: the previous reload's windows are still settling \
                         (a handler that reloads when its window is created loops)"
                    );
                } else {
                    // logged; the config has nobody to answer
                    let _logged = self.reload(Changes {
                        config: true,
                        settings: true,
                    });
                }
            }
            Command::Show(namespace, output) => {
                self.surfaces.show(&namespace, output.as_deref());
            }
            Command::ShowWith(namespace, argument) => {
                self.surfaces.show_with(&namespace, None, &argument);
            }
            Command::Hide(namespace, output) => {
                self.surfaces.hide(&namespace, output.as_deref());
            }
            Command::Toggle(namespace, output) => {
                self.surfaces.toggle(&namespace, output.as_deref());
            }
            Command::Follow(namespace, output) => {
                self.surfaces.follow(&namespace, output.as_deref());
            }
            Command::Request(request) => {
                if let ipc::Response::Error { message, .. } = self.request(request) {
                    warn!(message, "keybinding request failed");
                }
            }
            Command::Service {
                service,
                run,
                update,
            } => {
                if let Some(delivery) = self.services.update(service, run, update) {
                    self.deliver(&delivery);
                }
                self.show_focused_output();
            }
            Command::Attempts(service) => self.services.attempts_changed(service),
            Command::Ui(job) => job(&ui::Runtime {
                handle: &self.platform,
                surfaces: &self.surfaces,
                commands: &self.commands,
                watchdog: &self.watchdog,
            }),
            Command::KeyLocks(locks) => {
                if self.platform.set_locks(locks) {
                    self.surfaces.keyboard_changed();
                }
            }
            Command::Thaw(freeze) => {
                debug!("the reload's windows settled: demand thawed");
                self.services.thaw(freeze);
                if self.settling == Some(freeze) {
                    self.settling = None;
                }
            }
            // compiled above
            Command::FinishLoad => {}
            // `after_command` walks them
            Command::Walk => self.services.walking(),
            Command::Release(hold) => self.services.released(hold),
            Command::PlacementChanged => self.surfaces.placements_changed(),
            Command::LingerEnded => self.surfaces.lingers_ended(),
        }
        self.after_command();
    }

    /// Tells every window which output has the focus, when that changed: `Screen.focused`.
    fn show_focused_output(&self) {
        let focused = self.services.focused_output();
        if *self.focused_output.borrow() == focused {
            return;
        }
        for window in self.surfaces.windows() {
            if let Some(window) = window.as_any().downcast_ref::<Window>() {
                window.set_focused_output(focused.as_deref());
            }
        }
        *self.focused_output.borrow_mut() = focused;
    }

    /// Runs the `changed` handlers that the command set off, then walks the `Logic` windows. No
    /// frame builds their rows or settles their uses, so this is when an `if` that a command or
    /// another window's frame ([`Command::Walk`]) toggled takes effect.
    fn after_command(&self) {
        ChangeTracker::run_change_handlers();
        let logic: Vec<&Window> = self
            .surfaces
            .logic_windows()
            .filter_map(|window| window.as_any().downcast_ref::<Window>())
            .collect();
        for window in &logic {
            window.instantiate();
        }
        ChangeTracker::run_change_handlers();
        for window in logic {
            window.settle();
        }
    }

    /// Delivers a service's event to the window it answers, or the one on the focused output.
    fn deliver(&self, delivery: &Delivery) {
        let focused = self.services.focused_output();
        let delivered = self.surfaces.deliver(
            &delivery.name,
            focused.as_deref(),
            delivery.reply_to,
            delivery.input,
            &mut |window| {
                window
                    .as_any()
                    .downcast_ref::<Window>()?
                    .deliver(&delivery.name, &delivery.arguments)
            },
        );
        let accepted = match delivered {
            Ok(answer) => answer.accepted,
            Err(refusal) => {
                debug!(message = refusal.message, "event not handled");
                false
            }
        };
        if !accepted {
            self.pad_key_as_key(delivery);
        }
    }

    /// Sends a controller's `pad-key-pressed` as a key to the window with the keyboard, unless
    /// that window declares the handler itself. Called only when no handler answered
    /// `EventResult.accept`.
    fn pad_key_as_key(&self, delivery: &Delivery) {
        if delivery.name != PAD_KEY {
            return;
        }
        let Some(key) = delivery.arguments.first().and_then(|key| match key {
            slint_interpreter::Value::EnumerationValue(_, key) => crate::keys::pad_key(key),
            _ => None,
        }) else {
            return;
        };
        let declaring: Vec<&slint::Window> = self
            .surfaces
            .windows()
            .filter(|window| window.declares(PAD_KEY))
            .map(atria_framework::ShellWindow::window)
            .collect();
        if let Err(error) = self.platform.send_key_except(&declaring, key) {
            warn!(
                error = &error as &dyn std::error::Error,
                "sending a pad key"
            );
        }
    }

    /// Holds the reads of the hidden windows a call reaches, so its handler finds the services
    /// current; `None` when the request is no call or reaches only windows that count.
    fn hold_for(&self, request: &ipc::Request) -> Option<Hold> {
        let ipc::Request::Call { name, .. } = request else {
            return None;
        };
        let focused = self.services.focused_output();
        let uses: Vec<Rc<Use>> = self
            .surfaces
            .hidden_targets(name, focused.as_deref())
            .iter()
            .filter_map(|window| window.as_any().downcast_ref::<Window>())
            .flat_map(|window| window.uses().iter().cloned())
            .collect();
        (!uses.is_empty()).then(|| self.services.hold(&uses, Held::All))
    }

    fn request(&mut self, request: ipc::Request) -> ipc::Response {
        if !matches!(
            request,
            ipc::Request::Quit
                | ipc::Request::Stats
                | ipc::Request::Status
                | ipc::Request::Reload
                | ipc::Request::Version
                | ipc::Request::Log
        ) {
            self.finish_load();
        }
        let result = match request {
            ipc::Request::Reload => {
                let failed = self.reload(Changes {
                    config: true,
                    settings: true,
                });
                if failed.is_empty() {
                    Ok(None)
                } else {
                    Err(ipc::Refusal::new(ipc::ErrorCode::Failed, failed.join("; ")))
                }
            }
            ipc::Request::Quit => {
                if let Some(refusal) = quit_refusal(self.platform.lock_state()) {
                    Err(refusal)
                } else {
                    // the answer goes out before the loop ends
                    if let Err(error) = slint::quit_event_loop() {
                        error!(error = error_chain(&error), "quitting");
                    }
                    Ok(None)
                }
            }
            ipc::Request::Version => {
                return ipc::Response::version(env!("CARGO_PKG_VERSION").to_owned());
            }
            ipc::Request::Log => return ipc::Response::value(crate::recent_log::answer()),
            ipc::Request::List => {
                return ipc::Response::listing(self.surfaces.listing());
            }
            ipc::Request::Show {
                namespace,
                argument,
                output,
            } => self
                .surfaces
                .show_with(&namespace, output.as_deref(), &argument)
                .then_some(None)
                .ok_or_else(|| self.surfaces.no_window(&namespace, output.as_deref())),
            ipc::Request::Hide { namespace, output } => self
                .surfaces
                .hide(&namespace, output.as_deref())
                .then_some(None)
                .ok_or_else(|| self.surfaces.no_window(&namespace, output.as_deref())),
            ipc::Request::Toggle { namespace, output } => self
                .surfaces
                .toggle(&namespace, output.as_deref())
                .then_some(None)
                .ok_or_else(|| self.surfaces.no_window(&namespace, output.as_deref())),
            ipc::Request::Call { name, args, .. } => self
                .surfaces
                .call(&name, &args, self.services.focused_output().as_deref())
                .map(|value| (!value.is_empty()).then_some(value)),
            ipc::Request::Action { .. } => self.action(&request),
            // the socket's is answered with the process numbers too (stats_response)
            ipc::Request::Stats => {
                return ipc::Response::stats(self.stats());
            }
            ipc::Request::Status => return ipc::Response::status(self.status()),
            ipc::Request::Why { global } => {
                return self
                    .why(&global)
                    .map_or_else(Into::into, ipc::Response::why);
            }
            ipc::Request::Elements {
                namespace,
                selector,
                output,
            } => return self.elements_response(&namespace, output.as_deref(), &selector),
            ipc::Request::Tree { namespace, output } => {
                return self.tree_response(namespace.as_deref(), output.as_deref());
            }
            ipc::Request::Activate {
                namespace,
                selector,
                output,
            } => self
                .elements(&namespace, output.as_deref(), &selector)
                .and_then(|found| elements::activate(&selector, &found))
                .map(|()| None),
            ipc::Request::Tap { namespace, x, y } => self
                .tap(&namespace, (f64::from(x), f64::from(y)))
                .map(|()| None),
            ipc::Request::TestEvents { after } => {
                crate::test_events::answer(self.testing, after).map(Some)
            }
        };
        match result {
            Ok(value) => ipc::Response::value(value),
            Err(refusal) => refusal.into(),
        }
    }

    /// Sends the internal action an `action` request names.
    fn action(&self, request: &ipc::Request) -> Result<Option<String>, ipc::Refusal> {
        let ipc::Request::Action {
            global,
            action,
            args,
        } = request
        else {
            return Ok(None);
        };
        self.services
            .send_internal(global, action, args)
            .map(|()| None)
    }

    /// The answer to an `elements` request.
    fn elements_response(
        &self,
        namespace: &str,
        output: Option<&str>,
        selector: &ipc::Selector,
    ) -> ipc::Response {
        match self.elements(namespace, output, selector) {
            Ok(found) => {
                ipc::Response::elements(found.into_iter().map(|(element, _)| element).collect())
            }
            Err(refusal) => refusal.into(),
        }
    }

    /// The answer to a `tree` request: the windows with `namespace` (every one when `None`), a
    /// hidden one without its elements.
    fn tree_response(&self, namespace: Option<&str>, output: Option<&str>) -> ipc::Response {
        let error = self.error.as_ref().filter(|_| {
            output.is_none()
                && namespace.is_none_or(|namespace| namespace == error_surface::NAMESPACE)
        });
        let mut windows = Vec::new();
        if namespace != Some(error_surface::NAMESPACE) {
            for (namespace, output, shown, window) in
                self.surfaces.windows_with_state(namespace, output)
            {
                let root = window
                    .as_any()
                    .downcast_ref::<Window>()
                    .filter(|_| shown)
                    .and_then(|window| {
                        elements::tree(window, &|popup| self.platform.popup_origin(popup))
                    });
                windows.push(ipc::TreeWindow {
                    namespace: namespace.to_owned(),
                    output: output.map(str::to_owned),
                    shown,
                    root,
                });
            }
        }
        if let Some(error) = error {
            windows.push(ipc::TreeWindow {
                namespace: error_surface::NAMESPACE.to_owned(),
                output: None,
                shown: true,
                root: elements::tree_in(error.instance(), &|_| None),
            });
        }
        match namespace {
            Some(namespace) if windows.is_empty() => {
                let mut refusal = self.surfaces.no_window_named(namespace, output);
                let mut known: Vec<String> = self
                    .surfaces
                    .windows_with_state(None, None)
                    .map(|(namespace, ..)| format!("`{namespace}`"))
                    .collect();
                known.dedup();
                if !known.is_empty() {
                    refusal.message =
                        format!("{}; the windows are {}", refusal.message, known.join(", "));
                }
                refusal.into()
            }
            _ => ipc::Response::tree(ipc::Tree { windows }),
        }
    }

    /// Taps the window with `namespace` at `position`, for the tests (`ATRIA_TEST_MODE=1`).
    fn tap(&self, namespace: &str, position: (f64, f64)) -> Result<(), ipc::Refusal> {
        if !self.testing {
            return Err(elements::not_testing());
        }
        let mut windows = self.surfaces.windows_named(namespace, None);
        let (Some((_, window)), None) = (windows.next(), windows.next()) else {
            return Err(self.surfaces.no_window_named(namespace, None));
        };
        self.platform
            .tap(window.window(), position)
            .map_err(|error| ipc::Refusal::new(ipc::ErrorCode::Failed, error.to_string()))
    }

    /// The elements of the windows with `namespace` that the selector keeps, with their handles,
    /// for the tests (`ATRIA_TEST_MODE=1`).
    fn elements(
        &self,
        namespace: &str,
        output: Option<&str>,
        selector: &ipc::Selector,
    ) -> Result<Vec<elements::Found>, ipc::Refusal> {
        if !self.testing {
            return Err(elements::not_testing());
        }
        if let Some(error) = self
            .error
            .as_ref()
            .filter(|_| namespace == error_surface::NAMESPACE)
        {
            return Ok(elements::find_in(
                error.instance(),
                namespace,
                None,
                selector,
                &|_| None,
            ));
        }
        let mut windows = self.surfaces.windows_named(namespace, output).peekable();
        if windows.peek().is_none() {
            return Err(self.surfaces.no_window_named(namespace, output));
        }
        Ok(windows
            .filter_map(|(output, window)| {
                let window = window.as_any().downcast_ref::<Window>()?;
                Some(elements::find(
                    window,
                    namespace,
                    output,
                    selector,
                    &|popup| self.platform.popup_origin(popup),
                ))
            })
            .flatten()
            .collect())
    }

    /// The numbers of everything but the process, read from counters and states, for `stats`.
    fn stats(&self) -> ipc::Stats {
        let mut caches = self.services.caches();
        caches.extend(stats::fonts());
        stats::assemble(
            self.config_stats.clone(),
            self.surfaces.window_stats(),
            self.services.status(),
            atria_core::service_metrics(),
            &|global| self.services.service_of(global),
            caches,
        )
    }

    /// Each service's state and what the windows count of it, for `status`.
    fn status(&self) -> Vec<ipc::Service> {
        let mut services = self.services.status();
        stats::add_demand(&mut services, &self.surfaces.window_stats());
        services
    }

    /// Why the service behind `global` runs or doesn't, for `why`.
    fn why(&self, global: &str) -> Result<ipc::Why, ipc::Refusal> {
        let windows: Vec<(String, &[Rc<Use>])> = self
            .surfaces
            .windows()
            .filter_map(|window| window.as_any().downcast_ref::<Window>())
            .map(|window| (window.label(), window.uses()))
            .collect();
        self.services.why(global, &windows)
    }

    /// Reloads what `changes` names; what failed to load, each in a few words, is returned (and
    /// logged).
    fn reload(&mut self, changes: Changes) -> Vec<String> {
        info!(
            config = changes.config,
            settings = changes.settings,
            "reloading"
        );
        let mut failed = Vec::new();
        if changes.settings {
            failed.extend(self.load_settings(false));
        }
        if changes.config {
            failed.extend(self.load());
        }
        failed
    }

    /// Loads settings.toml. A file that doesn't parse leaves the defaults at startup and the
    /// values in use on reload; then its problem is returned.
    fn load_settings(&mut self, startup: bool) -> Option<String> {
        let path = &self.paths.settings;
        match Settings::load(path) {
            Ok(settings) => {
                if let Some(sketch) = &self.sketch {
                    sketch.set_options(sketch_options(&settings));
                }
                self.surfaces.set_settings(settings, path.clone());
                None
            }
            Err(problem) => {
                let problem = Diagnostic::from(&problem).short(&self.paths.config);
                if startup {
                    error!(%problem, "settings not loaded, using the defaults");
                } else {
                    error!(%problem, "settings not loaded, keeping the ones in use");
                }
                Some(problem)
            }
        }
    }

    /// Compiles the config and shows its windows. A config that doesn't compile leaves the
    /// previous version running; before any version has loaded, its errors are shown instead.
    /// Then the first error is returned.
    ///
    /// The services the new windows reference start before the windows are made; the others stop
    /// once the old windows are gone. A reload holds the demand from before the swap until the
    /// new windows have drawn, so a service the new windows want as the old ones did sees no
    /// change.
    ///
    /// The first load compiles the windows that show at once, and the ones that wait to be shown
    /// after the first frame ([`Self::finish_load`]); a reload compiles them all, so the old
    /// windows stay until the new ones are there.
    fn load(&mut self) -> Option<String> {
        let split = if self.loaded {
            None
        } else {
            config::startup_split(&self.paths.config)
        };
        let before_compile = stats::mark();
        let compiled = match &split {
            Some(split) => config::compile_exports(&self.paths.config, &self.library, &split.first),
            None => config::compile(&self.paths.config, &self.library),
        };
        let compiled = match compiled {
            Ok(compiled) => compiled,
            Err(errors) => return Some(self.report(&errors)),
        };
        let after_compile = stats::mark();
        heap::release_freed();
        let after_trim = stats::mark();
        let mut config_stats = ipc::Config {
            loads: self.config_stats.loads.saturating_add(1),
            compile_ms: u64::try_from(compiled.elapsed.as_millis()).unwrap_or(u64::MAX),
            before_compile,
            after_compile,
            after_trim,
            compile_heap: 0,
            size: compiled.size,
        };
        config_stats.add_compile_heap(&before_compile, &after_trim);
        self.config_stats = config_stats;
        for warning in &compiled.warnings {
            warn!(
                warning = %warning.short(&self.paths.config),
                help = warning.help.as_deref(),
                "config warning"
            );
        }
        self.deferred = split.map(|split| Deferred {
            exports: split.deferred,
            warned: compiled
                .warnings
                .iter()
                .map(|warning| warning.short(&self.paths.config))
                .collect(),
        });
        let reloading = self.loaded;
        self.services.load(&compiled.windows);
        let kinds = self.kinds(compiled.windows);
        let freeze = reloading.then(|| self.services.freeze());
        if freeze.is_some() {
            self.settling = freeze;
        }
        self.surfaces.replace(kinds);
        self.services.settle_lifetime();
        self.after_command();
        // a reload's old windows were freed only now, after the trim above
        heap::release_freed_soon();
        let commands = self.commands.clone();
        if let Some(freeze) = freeze {
            self.surfaces
                .after_settled(SETTLE_LIMIT, move || commands.send(Command::Thaw(freeze)));
        } else if self.deferred.is_some() {
            self.surfaces.after_settled(FIRST_FRAME_LIMIT, move || {
                commands.send(Command::FinishLoad);
            });
        }
        self.error = None;
        self.loaded = true;
        None
    }

    /// Compiles the windows the first load left for after the first frame, and adds them: the
    /// services they reference start, and none stops. Nothing to do when there are none.
    ///
    /// The config is one config: when this half doesn't compile, the windows already shown go
    /// and the errors are shown instead.
    fn finish_load(&mut self) {
        let Some(deferred) = self.deferred.take() else {
            return;
        };
        let before_compile = stats::mark();
        match config::compile_exports(&self.paths.config, &self.library, &deferred.exports) {
            Ok(compiled) => {
                heap::release_freed();
                let config_stats = &mut self.config_stats;
                config_stats.compile_ms = config_stats.compile_ms.saturating_add(
                    u64::try_from(compiled.elapsed.as_millis()).unwrap_or(u64::MAX),
                );
                config_stats.add_compile_heap(&before_compile, &stats::mark());
                config_stats.size = config::add_sizes(config_stats.size, compiled.size);
                for warning in &compiled.warnings {
                    let short = warning.short(&self.paths.config);
                    if !deferred.warned.contains(&short) {
                        warn!(warning = %short, help = warning.help.as_deref(), "config warning");
                    }
                }
                self.services.add(&compiled.windows);
                let kinds = self.kinds(compiled.windows);
                self.surfaces.add(kinds);
                self.after_command();
            }
            Err(errors) => {
                self.surfaces.clear();
                self.loaded = false;
                self.services.load(&[]);
                self.services.settle_lifetime();
                self.report(&errors);
            }
        }
    }

    /// Logs a config's errors and, before any version has loaded, shows them. Returns the first.
    fn report(&mut self, errors: &[Diagnostic]) -> String {
        for diagnostic in errors {
            error!(
                diagnostic = %diagnostic.short(&self.paths.config),
                help = diagnostic.help.as_deref(),
                "config error"
            );
        }
        if self.loaded {
            warn!("the config doesn't compile: the previous version keeps running");
        } else if let Some(surface) = &self.error {
            surface.update(errors, &self.paths.config);
        } else {
            self.error =
                ErrorSurface::show(&self.platform, errors, &self.paths.config, self.hot_reload);
        }
        let first = errors
            .first()
            .map(|first| first.short(&self.paths.config))
            .unwrap_or_default();
        format!("the config doesn't compile: {first}")
    }

    fn kinds(
        &self,
        windows: Vec<slint_interpreter::ComponentDefinition>,
    ) -> Vec<Box<dyn WindowKind>> {
        let context = Rc::new(Context {
            commands: self.commands.clone(),
            services: self.services.clone(),
            deferrals: self.deferrals.clone(),
            shared: Some(self.shared.clone()),
            config_dir: self.paths.config.clone(),
            events: self.services.event_names(),
            library: RUNTIME_GLOBALS
                .iter()
                .copied()
                .chain(
                    self.services
                        .registry()
                        .tables()
                        .globals()
                        .map(|(global, _)| global),
                )
                .collect(),
        });
        windows
            .into_iter()
            .map(|definition| {
                Box::new(Kind::new(definition, Rc::clone(&context))) as Box<dyn WindowKind>
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    #[test]
    fn the_input_method_policy_reaches_the_protocols_config_in_either_order() {
        let policy = |builder: &ShellBuilder| builder.protocols.as_ref().unwrap().input_method();
        let builder = Shell::builder();
        assert_eq!(policy(&builder), InputMethodPolicy::Off);
        let builder = builder.input_method(InputMethodPolicy::Touch);
        assert_eq!(policy(&builder), InputMethodPolicy::Touch);
        let socket = atria_protocols::ProtocolsConfig::new("sock", InputMethodPolicy::Always);
        let replaced = builder
            .replace::<atria_protocols::Protocols>(socket.clone())
            .input_method(InputMethodPolicy::Off);
        assert_eq!(policy(&replaced), InputMethodPolicy::Off);
        assert_eq!(socket.input_method(), InputMethodPolicy::Always);
        let early = Shell::builder()
            .input_method(InputMethodPolicy::Always)
            .replace::<atria_protocols::Protocols>(socket.clone());
        assert_eq!(policy(&early), InputMethodPolicy::Always);
        assert_eq!(socket.input_method(), InputMethodPolicy::Always);
        assert!(early.build().is_ok());
    }

    #[test]
    fn a_shell_doesnt_watch_the_config_unless_asked() {
        let hot = |builder: ShellBuilder| builder.build().map(|shell| shell.hot_reload);
        assert!(!hot(Shell::builder()).unwrap());
        assert!(hot(Shell::builder().hot_reload(true)).unwrap());
    }

    #[test]
    fn a_replaced_service_keeps_its_place_and_the_globals_stay_declared_once() {
        let before = Shell::builder().build().unwrap().registry;
        let index = before.index("lock").unwrap();
        let ui = Shell::builder().ui();
        let config = atria_lock::LockConfig::new(
            atria_lock::Backends {
                system_bus: None,
                marker: None,
                started: Instant::now(),
            },
            PathBuf::from("atria-lock-auth"),
            vec![atria_lock::MethodSpec::password()],
            ui,
        );
        let after = Shell::builder()
            .replace::<atria_lock::Lock>(config)
            .build()
            .unwrap()
            .registry;
        assert_eq!(after.len(), before.len());
        assert_eq!(after.index("lock"), Some(index));
    }

    /// A Hyprland instance directory with an event socket and a lock naming the running test.
    fn live_hyprland() -> (
        tempfile::TempDir,
        atria_hyprland::Sockets,
        std::os::unix::net::UnixListener,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let sockets = atria_hyprland::Sockets::in_dir(dir.path());
        let events = std::os::unix::net::UnixListener::bind(&sockets.events).unwrap();
        std::fs::write(
            dir.path().join("hyprland.lock"),
            format!("{}\nwayland-1\n", std::process::id()),
        )
        .unwrap();
        (dir, sockets, events)
    }

    /// A socket niri listens on.
    fn live_niri() -> (tempfile::TempDir, PathBuf, std::os::unix::net::UnixListener) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("niri.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        (dir, socket, listener)
    }

    /// A socket sway listens on.
    fn live_sway() -> (tempfile::TempDir, PathBuf, std::os::unix::net::UnixListener) {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("sway-ipc.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        (dir, socket, listener)
    }

    fn compositor_shell(
        hyprland: Option<atria_hyprland::Sockets>,
        niri: Option<PathBuf>,
        sway: Option<PathBuf>,
    ) -> Shell {
        Shell::bare()
            .compositor(
                atria_hyprland::HyprlandConfig::new(
                    hyprland.filter(atria_hyprland::Sockets::is_live),
                    |_| {},
                ),
                atria_niri::NiriConfig::new(niri.filter(|socket| atria_niri::is_live(socket))),
                atria_sway::SwayConfig::new(
                    sway.filter(|socket| atria_sway::is_live(socket)),
                    |_| {},
                ),
                atria_protocols::ProtocolsConfig::new(
                    "/nonexistent/wayland-0",
                    InputMethodPolicy::Off,
                ),
            )
            .build()
            .unwrap()
    }

    /// The service that serves `Compositor` in the session, and every global the library offers.
    fn compositor_session(
        hyprland: Option<atria_hyprland::Sockets>,
        niri: Option<PathBuf>,
        sway: Option<PathBuf>,
    ) -> (String, Vec<String>) {
        let shell = compositor_shell(hyprland, niri, sway);
        let serving: Vec<&str> = shell
            .registry
            .definitions()
            .filter(|definition| {
                definition
                    .globals
                    .iter()
                    .any(|global| global.name == "Compositor")
            })
            .map(|definition| definition.service)
            .collect();
        assert_eq!(
            serving.len(),
            1,
            "one service declares Compositor: {serving:?}"
        );
        let mut globals: Vec<String> = shell
            .registry
            .definitions()
            .flat_map(|definition| {
                definition
                    .globals
                    .iter()
                    .map(|global| global.name.to_owned())
            })
            .collect();
        globals.sort();
        (serving[0].to_owned(), globals)
    }

    #[test]
    fn the_session_is_hyprlands_first_then_niris_then_sways_then_the_protocols() {
        let (_dir, sockets, _events) = live_hyprland();
        let (_niri_dir, niri, _listener) = live_niri();
        let (_sway_dir, sway_socket, _sway_listener) = live_sway();
        let sway = Some(sway_socket);
        let served = |hyprland, niri, sway| compositor_session(hyprland, niri, sway).0;
        assert_eq!(
            served(Some(sockets.clone()), Some(niri.clone()), sway.clone()),
            "hyprland"
        );
        assert_eq!(served(None, Some(niri.clone()), sway.clone()), "niri");
        assert_eq!(served(None, Some(niri), None), "niri");
        // a signature whose instance is gone doesn't claim a sway or niri session
        let gone = atria_hyprland::Sockets::in_dir(Path::new("/nonexistent/hypr"));
        assert_eq!(served(Some(gone), None, sway.clone()), "sway");
        assert_eq!(served(None, None, sway.clone()), "sway");
        // nor does a socket variable that names nobody
        let stale = Some(PathBuf::from("/nonexistent/niri.sock"));
        assert_eq!(served(None, stale, sway), "sway");
        // a `$SWAYSOCK` nobody listens on (a user manager that outlives sway keeps it) doesn't
        // claim the session either
        let stale_sway = Some(PathBuf::from("/nonexistent/sway-ipc.sock"));
        assert_eq!(served(None, None, stale_sway), "protocols");
        assert_eq!(served(Some(sockets), None, None), "hyprland");
        // no socket of any compositor's IPC: the protocols serve it
        assert_eq!(served(None, None, None), "protocols");
        assert_eq!(
            served(None, Some(PathBuf::from("/nonexistent/niri.sock")), None),
            "protocols"
        );
    }

    #[test]
    fn every_session_offers_sway_hyprland_niri_and_compositor() {
        let (_dir, sockets, _events) = live_hyprland();
        let (_niri_dir, niri, _listener) = live_niri();
        let all = [
            "Capture",
            "Clipboard",
            "Compositor",
            "Gamma",
            "Hyprland",
            "InputMethod",
            "Niri",
            "Outputs",
            "Sway",
        ]
        .map(str::to_owned);
        assert_eq!(compositor_session(Some(sockets), None, None).1, all);
        assert_eq!(compositor_session(None, Some(niri), None).1, all);
        assert_eq!(compositor_session(None, None, None).1, all);
    }

    #[test]
    fn the_compositors_beside_the_serving_one_declare_their_own_global_alone() {
        let (_dir, sockets, _events) = live_hyprland();
        let (_niri_dir, niri, _listener) = live_niri();
        let sessions = [
            (Some(sockets.clone()), Some(niri.clone()), "hyprland"),
            (None, Some(niri), "niri"),
            (None, None, "sway"),
            (None, None, "protocols"),
        ];
        for (hyprland, niri, serving) in sessions {
            let (_sway_dir, sway_socket, _sway_listener) = live_sway();
            let sway = (serving == "sway").then_some(sway_socket);
            let shell = compositor_shell(hyprland, niri, sway);
            for (service, global) in [("hyprland", "Hyprland"), ("niri", "Niri"), ("sway", "Sway")]
            {
                let definition = shell
                    .registry
                    .definitions()
                    .find(|definition| definition.service == service)
                    .unwrap();
                let globals: Vec<_> = definition
                    .globals
                    .iter()
                    .map(|global| global.name)
                    .collect();
                if service == serving {
                    assert_eq!(globals, [global, "Compositor"], "{service} serving");
                } else {
                    assert_eq!(globals, [global], "{service} beside {serving}");
                    assert_eq!(
                        definition.globals[0].needed,
                        atria_core::definition::Needed::ByReference
                    );
                }
            }
            let protocols = shell
                .registry
                .definitions()
                .find(|definition| definition.service == "protocols")
                .unwrap();
            assert_eq!(
                protocols
                    .globals
                    .iter()
                    .any(|global| global.name == "Compositor"),
                serving == "protocols",
                "protocols serving {serving}"
            );
            // serving `Compositor` doesn't keep the protocols running for a config that reads
            // none of their globals
            if let Some(compositor) = protocols
                .globals
                .iter()
                .find(|global| global.name == "Compositor")
            {
                assert_eq!(
                    compositor.needed,
                    atria_core::definition::Needed::ByReference
                );
            }
        }
    }

    /// The services that declare `Compositor` in the built shell.
    fn declaring_compositor(shell: &Shell) -> Vec<&'static str> {
        shell
            .registry
            .definitions()
            .filter(|definition| {
                definition
                    .globals
                    .iter()
                    .any(|global| global.name == "Compositor")
            })
            .map(|definition| definition.service)
            .collect()
    }

    #[test]
    fn the_session_is_chosen_from_the_configs_registered_by_build() {
        let (_dir, socket, _listener) = live_sway();
        let protocols = || {
            atria_protocols::ProtocolsConfig::new("/nonexistent/wayland-0", InputMethodPolicy::Off)
        };
        // a binary with no `$SWAYSOCK` that gives sway its socket gets sway behind `Compositor`
        let shell = Shell::bare()
            .compositor(
                atria_hyprland::HyprlandConfig::new(None, |_| {}),
                atria_niri::NiriConfig::new(None),
                atria_sway::SwayConfig::new(None, |_| {}),
                protocols(),
            )
            .replace::<atria_sway::Sway>(atria_sway::SwayConfig::new(Some(socket), |_| {}))
            .build()
            .unwrap();
        assert_eq!(declaring_compositor(&shell), ["sway"]);
        // and without it the protocols serve, whatever order the services came in
        let shell = Shell::bare()
            .replace::<atria_protocols::Protocols>(protocols())
            .compositor(
                atria_hyprland::HyprlandConfig::new(None, |_| {}),
                atria_niri::NiriConfig::new(None),
                atria_sway::SwayConfig::new(None, |_| {}),
                protocols(),
            )
            .replace::<atria_protocols::Protocols>(protocols())
            .build()
            .unwrap();
        assert_eq!(declaring_compositor(&shell), ["protocols"]);
    }

    #[test]
    fn a_compositor_service_registered_twice_fails_the_build_and_a_replace_does_not() {
        let twice = Shell::builder()
            .service::<atria_sway::Sway>(atria_sway::SwayConfig::new(None, |_| {}))
            .build();
        assert_matches!(twice, Err(Error::Duplicate(_)));
        let replaced = Shell::builder()
            .replace::<atria_sway::Sway>(atria_sway::SwayConfig::new(None, |_| {}))
            .build();
        assert!(replaced.is_ok());
    }

    #[test]
    fn a_compositor_config_replaced_after_the_library_was_asked_for_replaces_the_registered_one() {
        let mut builder = Shell::builder();
        // the library registers the compositor services, whose slots are empty afterwards
        let _library = builder.library_files();
        let shell = builder
            .replace::<atria_sway::Sway>(atria_sway::SwayConfig::new(None, |_| {}))
            .replace::<atria_protocols::Protocols>(atria_protocols::ProtocolsConfig::new(
                "/nonexistent/wayland-0",
                InputMethodPolicy::Off,
            ))
            .build();
        let shell = shell.expect("registered once");
        assert_eq!(declaring_compositor(&shell).len(), 1);
    }

    #[test]
    fn a_service_registered_twice_fails_the_build() {
        let shell = Shell::builder().service::<atria_clock::Clock>(()).build();
        assert_matches!(shell, Err(Error::Duplicate(_)));
    }

    #[test]
    fn quit_is_refused_while_the_session_is_locked_or_locking() {
        for lock in [LockState::Locking, LockState::Locked] {
            let refusal = quit_refusal(lock).unwrap();
            assert!(!refusal.hints.is_empty(), "{lock:?} says what to do");
            assert_eq!(refusal.code, ipc::ErrorCode::Refused);
        }
        for lock in [LockState::Unlocked, LockState::Refused] {
            assert_eq!(quit_refusal(lock), None, "{lock:?}");
        }
    }

    fn methods_in(settings: Option<&str>) -> Vec<atria_lock::MethodSpec> {
        let dir = tempfile::TempDir::new().unwrap();
        if let Some(text) = settings {
            std::fs::write(dir.path().join("settings.toml"), text).unwrap();
        }
        lock_methods(Some(dir.path()))
    }

    #[test]
    fn the_locks_methods_come_from_the_settings_and_a_bad_table_leaves_the_password() {
        let password = vec![atria_lock::MethodSpec::password()];
        assert_eq!(methods_in(None), password);
        assert_eq!(methods_in(Some("terminal = \"foot\"\n")), password);
        let two = methods_in(Some(
            "[atria.lock.methods.password]\n[atria.lock.methods.fingerprint]\npassive = true\n",
        ));
        let ids: Vec<_> = two.iter().map(|spec| spec.id.as_str()).collect();
        assert_eq!(ids, ["fingerprint", "password"]);
        // no typed method: a lock that only a reader unlocks could not be unlocked when it fails
        assert_eq!(
            methods_in(Some("[atria.lock.methods.fingerprint]\npassive = true\n")),
            password
        );
        // a file that doesn't parse has its problem reported where the settings load
        assert_eq!(methods_in(Some("[lock\n")), password);
    }

    fn sketch_in(settings: Option<&str>) -> atria_sketch::Options {
        let dir = tempfile::TempDir::new().unwrap();
        if let Some(text) = settings {
            std::fs::write(dir.path().join("settings.toml"), text).unwrap();
        }
        let settings = Settings::load(&dir.path().join("settings.toml")).unwrap_or_default();
        sketch_options(&settings)
    }

    #[test]
    fn the_drawing_options_come_from_the_settings_and_anything_else_leaves_the_defaults() {
        let default = atria_sketch::Options::default();
        assert_eq!(sketch_in(None), default);
        assert_eq!(sketch_in(Some("[atria.lock.methods.password]\n")), default);
        assert_eq!(sketch_in(Some("[atria]\nsketch = 3\n")), default);
        assert_eq!(
            sketch_in(Some("[atria.sketch]\ndefault-tool = \"nope\"\n")),
            default
        );
        let set = sketch_in(Some(
            "[atria.sketch]\ndefault-tool = \"arrow\"\nstroke-size = 9\n",
        ));
        assert_eq!(set.default_tool, atria_sketch::Tool::Arrow);
        assert_eq!(set.stroke_size, 9.0);
    }

    #[test]
    fn the_shell_registers_the_lock_service() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("settings.toml"),
            "[atria.lock.methods.password]\n[atria.lock.methods.face]\npassive = true\n",
        )
        .unwrap();
        let shell = Shell::builder().config_dir(dir.path()).build().unwrap();
        assert!(shell.registry.index("lock").is_some());
    }
}
