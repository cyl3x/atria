//! The [`Icons`] service: icons and pictures decoded off the services thread for the asks the
//! counting windows' bindings make, each kept only while it is asked; a picture whose file
//! changes is decoded again.
//!
//! **What holds the actor up:** nothing. A lookup runs on the blocking pool, a picture waits its
//! turn for the one decode at a time on a task of its own, and the answer comes back as a handler.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::future::{Future, ready};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};
use atria_core::definition::Length;
use atria_core::{
    Detail, FileEvent, FileWatch, FileWatchError, Pixels, error_chain, spawn_blocking,
};
use tokio::sync::Semaphore;
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::app::Resolver;
use crate::decode::{Candidate, load_first};
use crate::images::{Fit, decode_measured, path_of, side_of};
use crate::release;
use crate::theme::{Theme, Themes};
use crate::view::{
    AppIcon, Contain, Cover, Icon, IconsView, ImagesView, NotificationIcon, ThemedAppIcon,
    ThemedIcon, ThemedNotificationIcon,
};

/// How long a changed file stays quiet before its picture is decoded again.
const SETTLE: Duration = Duration::from_millis(200);

/// What the service publishes: nothing, the pictures are the answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IconsState;

/// Where the service looks.
#[derive(Debug, Clone)]
pub struct IconsConfig {
    /// The `applications` directories desktop entries are looked up in, in precedence order.
    pub applications: Vec<PathBuf>,
    /// What `~/` means in a picture's path.
    pub home: Option<PathBuf>,
    /// The theme icon names are looked up in when a config names none.
    pub theme: Theme,
}

impl IconsConfig {
    /// The machine's own: `$XDG_DATA_HOME` and `$XDG_DATA_DIRS` for the entries, `$HOME`, and
    /// GTK's icon theme.
    #[must_use]
    pub fn system() -> Self {
        let var = |name: &str| std::env::var(name).ok();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let config_home = var("XDG_CONFIG_HOME")
            .filter(|dir| dir.starts_with('/'))
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|home| home.join(".config")));
        Self {
            applications: Resolver::directories_from(var),
            home,
            theme: Theme::Gtk { config_home },
        }
    }
}

/// A picture a binding asks for.
#[derive(Debug, Clone, PartialEq)]
enum Request {
    ThemedIcon(ThemedIcon),
    Icon(Icon),
    AppIcon(AppIcon),
    NotificationIcon(NotificationIcon),
    ThemedAppIcon(ThemedAppIcon),
    ThemedNotificationIcon(ThemedNotificationIcon),
    Cover(Cover),
    Contain(Contain),
}

/// What decoding a request takes, made once the request is known to name something.
enum Job {
    Icon {
        candidates: Vec<Candidate>,
        size: u32,
        theme: String,
    },
    Picture {
        path: PathBuf,
        fit: Fit,
        width: u32,
        height: u32,
    },
}

impl Request {
    /// The path of the file a picture request names, when it names one.
    fn file(&self, home: Option<&Path>) -> Option<PathBuf> {
        match self.job(home)? {
            Job::Picture { path, .. } => Some(path),
            Job::Icon { .. } => None,
        }
    }

    /// What to decode; `None` for a request that names nothing: an empty name, no size, a path
    /// that is none or a box that is out of range.
    fn job(&self, home: Option<&Path>) -> Option<Job> {
        let icon = |candidates: Vec<Candidate>, theme: &str, size: Length, scale: f32| {
            let size = icon_side(size.0, scale);
            (!candidates.is_empty() && size > 0).then(|| Job::Icon {
                candidates,
                size,
                theme: theme.to_owned(),
            })
        };
        let picture = |path: &str, fit, width: Length, height: Length, scale: f32| {
            Some(Job::Picture {
                path: path_of(path, home)?,
                fit,
                width: side_of(picture_side(width.0, scale)?)?,
                height: side_of(picture_side(height.0, scale)?)?,
            })
        };
        match self {
            Self::ThemedIcon(ask) => {
                icon(themed(&ask.name), &ask.theme, ask.size, ask.window_scale)
            }
            Self::Icon(ask) => icon(themed(&ask.name), "", ask.size, ask.window_scale),
            Self::AppIcon(ask) => icon(app(&ask.app_id), "", ask.size, ask.window_scale),
            Self::ThemedAppIcon(ask) => {
                icon(app(&ask.app_id), &ask.theme, ask.size, ask.window_scale)
            }
            Self::NotificationIcon(ask) => icon(
                notification(&ask.image_icon, &ask.icon, &ask.desktop_entry),
                "",
                ask.size,
                ask.window_scale,
            ),
            Self::ThemedNotificationIcon(ask) => icon(
                notification(&ask.image_icon, &ask.icon, &ask.desktop_entry),
                &ask.theme,
                ask.size,
                ask.window_scale,
            ),
            Self::Cover(ask) => picture(
                &ask.path,
                Fit::Cover,
                ask.width,
                ask.height,
                ask.window_scale,
            ),
            Self::Contain(ask) => picture(
                &ask.path,
                Fit::Contain,
                ask.width,
                ask.height,
                ask.window_scale,
            ),
        }
    }

    fn is_picture(&self) -> bool {
        matches!(self, Self::Cover(_) | Self::Contain(_))
    }
}

/// `name` as a candidate for the theme alone, none when empty.
fn themed(name: &str) -> Vec<Candidate> {
    if name.is_empty() {
        Vec::new()
    } else {
        vec![Candidate::Theme(name.to_owned())]
    }
}

/// The application `id` as a candidate, none when empty.
fn app(id: &str) -> Vec<Candidate> {
    if id.is_empty() {
        Vec::new()
    } else {
        vec![Candidate::App(id.to_owned())]
    }
}

/// A notification's icons in the order they are tried: the names of `image_icon` and `icon`, then
/// the application of `desktop_entry`.
fn notification(image_icon: &str, icon: &str, desktop_entry: &str) -> Vec<Candidate> {
    let mut candidates = names([image_icon, icon]);
    candidates.extend(app(desktop_entry));
    candidates
}

/// The names that aren't empty, as candidates.
fn names<const N: usize>(names: [&str; N]) -> Vec<Candidate> {
    names
        .into_iter()
        .filter(|name| !name.is_empty())
        .map(|name| Candidate::Name(name.to_owned()))
        .collect()
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to a sensible icon size first"
)]
fn icon_side(size: f64, scale: f32) -> u32 {
    let pixels = size * f64::from(scale);
    if pixels.is_finite() {
        pixels.round().clamp(0.0, 1024.0) as u32
    } else {
        0
    }
}

/// The pixels of a picture's length at a window's scale; `None` for a length that is no number
/// or that no size can hold.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the float to int cast saturates, and a size past the limit is refused after"
)]
fn picture_side(length: f64, scale: f32) -> Option<i32> {
    let pixels = length * f64::from(scale);
    pixels.is_finite().then(|| pixels.round() as i32)
}

/// The icons and pictures service. It has no backend that can fail; between asks it keeps only
/// the default theme's name and the icon names of the app ids it looked up.
#[derive(Debug)]
pub struct Icons {
    home: Option<PathBuf>,
    themes: Arc<Themes>,
    applications: Arc<Mutex<Resolver>>,
    /// One permit, held while a picture decodes: one large decode at a time, so two outputs don't
    /// double the peak. A load waits for it before it takes a blocking thread, so the queue holds
    /// no thread.
    decoding: Arc<Semaphore>,
    /// Follows the files of the pictures asked for; present while there are any.
    watch: Option<FileWatch>,
    watched: BTreeSet<PathBuf>,
    /// The files that changed since their pictures were decoded.
    changed: BTreeSet<PathBuf>,
    /// When the changed files have been quiet long enough.
    reread_at: Option<Instant>,
}

impl Service for Icons {
    const NAME: &'static str = "icons";
    type Config = IconsConfig;
    type State = IconsState;
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<IconsView>()
            .query::<ThemedIcon>()
            .query::<Icon>()
            .query::<AppIcon>()
            .query::<NotificationIcon>()
            .query::<ThemedAppIcon>()
            .query::<ThemedNotificationIcon>();
        surface
            .global::<ImagesView>()
            .query::<Cover>()
            .query::<Contain>();
    }

    fn start(
        config: &IconsConfig,
        ctx: &mut Ctx<Self>,
    ) -> impl Future<Output = Result<Self, Infallible>> {
        ctx.publish(IconsState);
        ready(Ok(Self {
            home: config.home.clone(),
            themes: Arc::new(Themes::new(config.theme.clone())),
            applications: Arc::new(Mutex::new(Resolver::new(config.applications.clone()))),
            decoding: Arc::new(Semaphore::new(1)),
            watch: None,
            watched: BTreeSet::new(),
            changed: BTreeSet::new(),
            reread_at: None,
        }))
    }

    /// Each ask that names something is loaded once a binding asks it; the files of the asked
    /// pictures are followed, with the reread timer, while any is.
    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        for request in requests(needs) {
            if let Some(file) = request.file(self.home.as_deref()) {
                work.hold_for("watches", file, Self::watch, Self::unwatch);
            }
            work.hold_for("decodes", request, Self::load, Self::forget);
        }
        if self.watch.is_some() {
            work.poll("files", Self::poll_files, Self::file_event);
            work.at("rereads", self.reread_at, Self::reread);
        }
        work
    }
}

fn requests(needs: &Needs<Icons>) -> impl Iterator<Item = Request> + '_ {
    needs
        .queries::<ThemedIcon>()
        .cloned()
        .map(Request::ThemedIcon)
        .chain(needs.queries::<Icon>().cloned().map(Request::Icon))
        .chain(needs.queries::<AppIcon>().cloned().map(Request::AppIcon))
        .chain(
            needs
                .queries::<NotificationIcon>()
                .cloned()
                .map(Request::NotificationIcon),
        )
        .chain(
            needs
                .queries::<ThemedAppIcon>()
                .cloned()
                .map(Request::ThemedAppIcon),
        )
        .chain(
            needs
                .queries::<ThemedNotificationIcon>()
                .cloned()
                .map(Request::ThemedNotificationIcon),
        )
        .chain(needs.queries::<Cover>().cloned().map(Request::Cover))
        .chain(needs.queries::<Contain>().cloned().map(Request::Contain))
}

impl Icons {
    fn load(&mut self, request: &Request, ctx: &mut Ctx<Self>) {
        let Some(job) = request.job(self.home.as_deref()) else {
            return;
        };
        let (themes, applications) = (Arc::clone(&self.themes), Arc::clone(&self.applications));
        let decoding = Arc::clone(&self.decoding);
        let request = request.clone();
        ctx.spawn(
            async move {
                let pixels = match job {
                    Job::Icon {
                        candidates,
                        size,
                        theme,
                    } => {
                        decoded(move || {
                            let theme = if theme.is_empty() {
                                themes.name().to_owned()
                            } else {
                                theme
                            };
                            load_first(&candidates, size, &theme, &applications)
                        })
                        .await
                    }
                    Job::Picture {
                        path,
                        fit,
                        width,
                        height,
                    } => {
                        // the semaphore is never closed
                        let _one_at_a_time = decoding.acquire_owned().await.ok();
                        decoded(move || {
                            let (pixels, held) = decode_measured(&path, fit, width, height);
                            release::after(held);
                            if pixels.is_none() {
                                debug!(path = %path.display(), "a picture that doesn't decode");
                            }
                            pixels
                        })
                        .await
                    }
                };
                (request, pixels)
            },
            Self::loaded,
        );
    }

    /// The answer goes with its ask.
    fn forget(&mut self, _request: &Request, _ctx: &mut Ctx<Self>) {}

    fn loaded(&mut self, (request, pixels): (Request, Option<Pixels>), ctx: &mut Ctx<Self>) {
        let answer = atria_core::ImageAnswer(pixels);
        match &request {
            Request::ThemedIcon(ask) => ctx.answer(ask, answer),
            Request::Icon(ask) => ctx.answer(ask, answer),
            Request::AppIcon(ask) => ctx.answer(ask, answer),
            Request::NotificationIcon(ask) => ctx.answer(ask, answer),
            Request::ThemedAppIcon(ask) => ctx.answer(ask, answer),
            Request::ThemedNotificationIcon(ask) => ctx.answer(ask, answer),
            Request::Cover(ask) => ctx.answer(ask, answer),
            Request::Contain(ask) => ctx.answer(ask, answer),
        }
    }

    /// Follows `file`, whose picture is asked for: the name in its directory.
    fn watch(&mut self, file: &PathBuf, _ctx: &mut Ctx<Self>) {
        if self.watched.contains(file) {
            return;
        }
        if self.watch.is_none() {
            match FileWatch::new() {
                Ok(watch) => self.watch = Some(watch),
                Err(error) => {
                    warn!(error = %error_chain(&error), "pictures aren't followed");
                    return;
                }
            }
        }
        if let Some(watch) = &mut self.watch {
            match watch.add_name(file, Detail::Contents) {
                Ok(_id) => {
                    self.watched.insert(file.clone());
                }
                Err(FileWatchError::Missing { .. }) => {}
                Err(error) => {
                    warn!(error = %error_chain(&error), "a picture isn't followed");
                }
            }
        }
    }

    fn unwatch(&mut self, file: &PathBuf, _ctx: &mut Ctx<Self>) {
        self.watched.remove(file);
        self.changed.remove(file);
        if self.watched.is_empty() {
            self.watch = None;
            self.reread_at = None;
        }
    }

    fn poll_files(&mut self, cx: &mut Context<'_>) -> Poll<Result<FileEvent, FileWatchError>> {
        match &mut self.watch {
            Some(watch) => watch.poll_event(cx),
            None => Poll::Pending,
        }
    }

    /// A change of a name in a watched directory marks the files of that name.
    fn file_event(&mut self, event: Result<FileEvent, FileWatchError>, _ctx: &mut Ctx<Self>) {
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                warn!(error = %error_chain(&error), "following the pictures failed");
                return;
            }
        };
        match event {
            FileEvent::Entry { name, .. } => {
                let marked: Vec<PathBuf> = self
                    .watched
                    .iter()
                    .filter(|file| file.file_name() == Some(name.as_os_str()))
                    .cloned()
                    .collect();
                self.changed.extend(marked);
            }
            FileEvent::Lost => self.changed.extend(self.watched.iter().cloned()),
            FileEvent::Ended { .. } => {}
        }
        if !self.changed.is_empty() {
            self.reread_at = Some(Instant::now() + SETTLE);
        }
    }

    /// Decodes again the pictures of the files that changed.
    fn reread(&mut self, ctx: &mut Ctx<Self>) {
        self.reread_at = None;
        let changed = std::mem::take(&mut self.changed);
        let again: Vec<Request> = requests(ctx.needs())
            .filter(|request| {
                request.is_picture()
                    && request
                        .file(self.home.as_deref())
                        .is_some_and(|file| changed.contains(&file))
            })
            .collect();
        for request in again {
            self.load(&request, ctx);
        }
    }
}

/// Runs `job` on the blocking pool; a job that doesn't finish gives no picture.
async fn decoded(job: impl FnOnce() -> Option<Pixels> + Send + 'static) -> Option<Pixels> {
    match spawn_blocking(job).await {
        Ok(pixels) => pixels,
        Err(error) => {
            warn!(error = %error_chain(&error), "a picture load ended without an answer");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::path::Path;

    use atria_core::ImageAnswer;
    use atria_core::actor::Demand;
    use atria_core::definition::{
        AnyQuery, Callable, Demanded, Query, Service as _, Value, check_generated,
    };

    use super::*;

    fn config(applications: Vec<PathBuf>, home: Option<PathBuf>) -> IconsConfig {
        IconsConfig {
            applications,
            home,
            theme: Theme::Named("hicolor".to_owned()),
        }
    }

    fn lookup(name: &str) -> Icon {
        Icon {
            name: name.to_owned(),
            size: Length(4.0),
            window_scale: 2.0,
        }
    }

    fn cover(path: &str, side: f64) -> Cover {
        Cover {
            path: path.to_owned(),
            width: Length(side),
            height: Length(side),
            window_scale: 2.0,
        }
    }

    fn asking<Q: Query>(queries: impl IntoIterator<Item = Q>) -> Needs<Icons> {
        queries.into_iter().fold(Needs::default(), Needs::query)
    }

    async fn started(config: &IconsConfig) -> (Icons, Ctx<Icons>) {
        let mut ctx = Ctx::detached();
        let icons = Icons::start(config, &mut ctx).await.unwrap();
        (icons, ctx)
    }

    fn png(dir: &Path, name: &str, side: u32) -> String {
        let path = dir.join(name);
        image::RgbaImage::from_pixel(side, side, image::Rgba([0, 255, 0, 255]))
            .save(&path)
            .unwrap();
        path.display().to_string()
    }

    fn size_of(ctx: &Ctx<Icons>, ask: &impl Query<Answer = ImageAnswer>) -> Option<(u32, u32)> {
        let answer = ctx.answer_of(ask)?;
        answer.picture().map(|picture| picture.size())
    }

    /// The theme and the candidates a request decodes with.
    fn job_of(request: &Request) -> Option<(String, Vec<Candidate>)> {
        match request.job(None)? {
            Job::Icon {
                theme, candidates, ..
            } => Some((theme, candidates)),
            Job::Picture { .. } => None,
        }
    }

    #[test]
    fn the_themed_asks_name_their_theme_and_try_what_the_plain_ones_try() {
        let notification = |theme: &str| ThemedNotificationIcon {
            image_icon: String::new(),
            icon: "/tmp/own.png".into(),
            desktop_entry: "org.example.App".into(),
            theme: theme.into(),
            size: Length(40.0),
            window_scale: 1.0,
        };
        let plain = NotificationIcon {
            image_icon: String::new(),
            icon: "/tmp/own.png".into(),
            desktop_entry: "org.example.App".into(),
            size: Length(40.0),
            window_scale: 1.0,
        };
        let (theme, candidates) =
            job_of(&Request::ThemedNotificationIcon(notification("Papirus"))).unwrap();
        assert_eq!(theme, "Papirus");
        assert_eq!(
            candidates,
            [
                Candidate::Name("/tmp/own.png".into()),
                Candidate::App("org.example.App".into())
            ],
            "a path stays a candidate, which the theme alone couldn't give"
        );
        assert_eq!(
            job_of(&Request::NotificationIcon(plain)).unwrap().1,
            candidates
        );

        let app = ThemedAppIcon {
            app_id: "firefox".into(),
            theme: "Papirus".into(),
            size: Length(16.0),
            window_scale: 1.0,
        };
        assert_eq!(
            job_of(&Request::ThemedAppIcon(app.clone())),
            Some(("Papirus".into(), vec![Candidate::App("firefox".into())]))
        );
        let nothing = ThemedAppIcon {
            app_id: String::new(),
            ..app
        };
        assert_eq!(job_of(&Request::ThemedAppIcon(nothing)), None);
    }

    #[test]
    fn the_generated_files_are_the_committed_ones() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("ui");
        check_generated(&Icons::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn the_calls_of_the_windows_are_asks() {
        let definition = Icons::definition();
        let mut demanded = Demanded::default();
        demanded.call(
            "Icons",
            "icon",
            vec![Value::from("folder"), Value::Number(16.0)],
            1.0,
        );
        demanded.call(
            "Icons",
            "icon",
            vec![Value::from("folder"), Value::Number(16.0)],
            1.0,
        );
        demanded.call(
            "Images",
            "cover",
            vec![
                Value::from("/a.png"),
                Value::Number(8.0),
                Value::Number(6.0),
            ],
            1.0,
        );
        let demand = definition.demand(&demanded, &mut |_| {});
        assert_eq!(demand.queries::<Icon>().count(), 1);
        assert_eq!(demand.queries::<Cover>().count(), 1);
        let global = &definition.globals[0];
        assert_matches!(global.callable("icon"), Some(Callable::Query(_)));
        assert_eq!(
            definition.demand(&Demanded::default(), &mut |_| {}),
            Demand::default(),
            "nothing asked, nothing loaded"
        );
    }

    #[test]
    fn the_pixels_are_the_size_asked_times_the_windows_scale() {
        let pixels = |scale: f32| match Request::Icon(Icon {
            name: "folder".to_owned(),
            size: Length(16.0),
            window_scale: scale,
        })
        .job(None)
        {
            Some(Job::Icon { size, .. }) => size,
            _ => 0,
        };
        assert_eq!((pixels(1.0), pixels(1.5), pixels(2.0)), (16, 24, 32));
        let box_of = |scale: f32| match (Request::Cover(Cover {
            window_scale: scale,
            ..cover("/a.png", 8.0)
        }))
        .job(None)
        {
            Some(Job::Picture { width, height, .. }) => (width, height),
            _ => (0, 0),
        };
        assert_eq!((box_of(1.0), box_of(2.0)), ((8, 8), (16, 16)));
    }

    #[test]
    fn the_same_icon_at_two_scales_is_two_asks() {
        let at = |window_scale| Icon {
            window_scale,
            ..lookup("folder")
        };
        assert_ne!(AnyQuery::new(at(1.0)), AnyQuery::new(at(2.0)));
        assert_eq!(AnyQuery::new(at(2.0)), AnyQuery::new(at(2.0)));
        let mut demanded = Demanded::default();
        for scale in [1.0, 2.0, 2.0] {
            demanded.call(
                "Icons",
                "icon",
                vec![Value::from("folder"), Value::Number(4.0)],
                scale,
            );
        }
        let demand = Icons::definition().demand(&demanded, &mut |_| {});
        let mut scales: Vec<f32> = demand
            .queries::<Icon>()
            .map(|ask| ask.window_scale)
            .collect();
        scales.sort_by(f32::total_cmp);
        assert_eq!(scales, [1.0, 2.0]);
    }

    #[test]
    fn the_scale_is_no_argument_of_the_generated_calls() {
        let source = Icons::definition().globals[0].slint();
        assert!(source.contains("pure callback icon(name: string, size: length) -> image;"));
        assert!(!source.contains("scale"), "{source}");
    }

    #[test]
    fn work_is_a_table_of_needs() {
        let icons = Icons {
            home: None,
            themes: Arc::new(Themes::new(Theme::Named("hicolor".into()))),
            applications: Arc::new(Mutex::new(Resolver::new(Vec::new()))),
            decoding: Arc::new(Semaphore::new(1)),
            watch: None,
            watched: BTreeSet::new(),
            changed: BTreeSet::new(),
            reread_at: None,
        };
        let rows = [
            (Needs::default(), 0),
            (Needs::default().query(lookup("folder")), 1),
            (
                Needs::default().query(cover("/a.png", 8.0)).query(Contain {
                    path: "/a.png".to_owned(),
                    width: Length(8.0),
                    height: Length(8.0),
                    window_scale: 2.0,
                }),
                // a load each, and one watch of the file they share
                3,
            ),
        ];
        for (demand, count) in rows {
            assert_eq!(icons.work(&demand).described().len(), count);
        }
    }

    #[tokio::test]
    async fn a_picture_loads_once_and_is_then_the_same_image() {
        let dir = tempfile::tempdir().unwrap();
        let path = png(dir.path(), "a.png", 40);
        let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
        let ask = cover(&path, 4.0);
        ctx.set_needs(&asking([ask.clone()]));
        icons.load(&Request::Cover(ask.clone()), &mut ctx);
        assert_eq!(size_of(&ctx, &ask), None, "empty while it loads");
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        // the length asked times the window's scale
        assert_eq!(size_of(&ctx, &ask), Some((8, 8)));
        let answer = ctx.answer_of(&ask).unwrap();
        assert_eq!(answer.clone(), *answer, "one answer, the same pixels");
    }

    #[tokio::test]
    async fn a_picture_at_scale_one_has_the_pixels_asked() {
        let dir = tempfile::tempdir().unwrap();
        let path = png(dir.path(), "a.png", 40);
        let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
        let ask = Cover {
            window_scale: 1.0,
            ..cover(&path, 4.0)
        };
        ctx.set_needs(&asking([ask.clone()]));
        icons.load(&Request::Cover(ask.clone()), &mut ctx);
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        assert_eq!(size_of(&ctx, &ask), Some((4, 4)));
    }

    #[tokio::test]
    async fn names_that_name_nothing_start_no_load() {
        let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
        for path in [
            "file:///tmp/a.png",
            "a.png",
            "https://example.org/a.png",
            "~/a.png",
            "",
        ] {
            icons.load(&Request::Cover(cover(path, 8.0)), &mut ctx);
        }
        for side in [0.0, -4.0, 9000.0] {
            icons.load(&Request::Cover(cover("/tmp/a.png", side)), &mut ctx);
        }
        icons.load(&Request::Icon(lookup("")), &mut ctx);
        icons.load(
            &Request::Icon(Icon {
                name: "x".into(),
                size: Length(0.0),
                window_scale: 2.0,
            }),
            &mut ctx,
        );
        icons.load(
            &Request::AppIcon(AppIcon {
                app_id: String::new(),
                size: Length(4.0),
                window_scale: 2.0,
            }),
            &mut ctx,
        );
        // nothing was started, so there is nothing to settle
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
    }

    #[tokio::test]
    async fn a_tilde_path_is_read_from_the_home_directory_given() {
        let dir = tempfile::tempdir().unwrap();
        png(dir.path(), "face.png", 8);
        let (mut icons, mut ctx) = started(&config(Vec::new(), Some(dir.path().to_owned()))).await;
        let ask = Contain {
            path: "~/face.png".to_owned(),
            width: Length(8.0),
            height: Length(8.0),
            window_scale: 2.0,
        };
        ctx.set_needs(&asking([ask.clone()]));
        icons.load(&Request::Contain(ask.clone()), &mut ctx);
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        assert!(size_of(&ctx, &ask).is_some());
    }

    #[tokio::test]
    async fn a_missing_file_is_answered_empty() {
        let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
        let ask = cover("/nonexistent/none.png", 8.0);
        ctx.set_needs(&asking([ask.clone()]));
        icons.load(&Request::Cover(ask.clone()), &mut ctx);
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        assert_eq!(ctx.answer_of(&ask), Some(&ImageAnswer(None)));
    }

    #[tokio::test]
    async fn every_picture_asked_is_kept_however_many_bytes_they_hold() {
        // each decoded picture is its ask's answer, so none is dropped for another: with a
        // budget of one picture, all of them stay while they are asked
        let dir = tempfile::tempdir().unwrap();
        let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
        let queries: Vec<Cover> = (0..6)
            .map(|number| cover(&png(dir.path(), &format!("{number}.png"), 64), 32.0))
            .collect();
        ctx.set_needs(&asking(queries.iter().cloned()));
        for ask in &queries {
            icons.load(&Request::Cover(ask.clone()), &mut ctx);
        }
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        for ask in &queries {
            assert_eq!(size_of(&ctx, ask), Some((64, 64)));
        }
    }

    #[tokio::test]
    async fn more_than_five_hundred_icons_are_all_answered() {
        let dir = tempfile::tempdir().unwrap();
        let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
        let queries: Vec<Contain> = (0..520)
            .map(|number| Contain {
                path: format!("/nonexistent/{number}.png"),
                width: Length(4.0),
                height: Length(4.0),
                window_scale: 2.0,
            })
            .collect();
        drop(dir);
        ctx.set_needs(&asking(queries.iter().cloned()));
        for ask in &queries {
            icons.load(&Request::Contain(ask.clone()), &mut ctx);
        }
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        assert!(queries.iter().all(|ask| ctx.answer_of(ask).is_some()));
    }

    #[test]
    fn queued_loads_hold_no_blocking_thread() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(2)
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
            // a decode in progress
            let held = Arc::clone(&icons.decoding).try_acquire_owned().unwrap();
            let queries: Vec<Cover> = (0..6)
                .map(|number| cover(&png(dir.path(), &format!("{number}.png"), 40), 8.0))
                .collect();
            ctx.set_needs(&asking(queries.iter().cloned()));
            for ask in &queries {
                icons.load(&Request::Cover(ask.clone()), &mut ctx);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            tokio::time::timeout(Duration::from_secs(2), spawn_blocking(|| ()))
                .await
                .expect("the queued loads hold the blocking threads")
                .unwrap();
            drop(held);
            Ctx::settle(&mut icons, &mut ctx).await.unwrap();
            assert!(queries.iter().all(|ask| size_of(&ctx, ask).is_some()));
        });
    }

    #[tokio::test]
    async fn a_changed_file_is_decoded_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = png(dir.path(), "wall.png", 40);
        let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
        let ask = Contain {
            path: path.clone(),
            width: Length(100.0),
            height: Length(100.0),
            window_scale: 2.0,
        };
        ctx.set_needs(&asking([ask.clone()]));
        icons.watch(&PathBuf::from(&path), &mut ctx);
        icons.load(&Request::Contain(ask.clone()), &mut ctx);
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        assert_eq!(size_of(&ctx, &ask), Some((40, 40)));

        png(dir.path(), "wall.png", 20);
        let event = std::future::poll_fn(|cx| icons.poll_files(cx)).await;
        icons.file_event(event, &mut ctx);
        assert!(icons.reread_at.is_some());
        icons.reread(&mut ctx);
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        assert_eq!(size_of(&ctx, &ask), Some((20, 20)));
    }

    #[tokio::test]
    async fn a_file_that_appears_later_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("later.png");
        let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
        let ask = Contain {
            path: path.display().to_string(),
            width: Length(100.0),
            height: Length(100.0),
            window_scale: 2.0,
        };
        ctx.set_needs(&asking([ask.clone()]));
        icons.watch(&path, &mut ctx);
        icons.load(&Request::Contain(ask.clone()), &mut ctx);
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        assert_eq!(size_of(&ctx, &ask), None);

        png(dir.path(), "later.png", 12);
        let event = std::future::poll_fn(|cx| icons.poll_files(cx)).await;
        icons.file_event(event, &mut ctx);
        icons.reread(&mut ctx);
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        assert_eq!(size_of(&ctx, &ask), Some((12, 12)));
    }

    #[test]
    fn the_watch_goes_with_the_last_picture() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let dir = tempfile::tempdir().unwrap();
            let (mut icons, mut ctx) = started(&config(Vec::new(), None)).await;
            let one = dir.path().join("one.png");
            let two = dir.path().join("two.png");
            icons.watch(&one, &mut ctx);
            icons.watch(&two, &mut ctx);
            assert!(icons.watch.is_some());
            icons.unwatch(&one, &mut ctx);
            assert!(icons.watch.is_some());
            icons.unwatch(&two, &mut ctx);
            assert!(
                icons.watch.is_none(),
                "no descriptor while nothing is asked"
            );
        });
    }

    #[tokio::test]
    async fn an_application_resolves_through_its_entry_and_the_class() {
        let dir = tempfile::tempdir().unwrap();
        let exact = png(dir.path(), "exact.png", 5);
        let apps = dir.path().join("applications");
        std::fs::create_dir_all(apps.join("wine")).unwrap();
        std::fs::write(
            apps.join("wine/notepad.desktop"),
            format!("[Desktop Entry]\nName=N\nIcon={exact}\n"),
        )
        .unwrap();
        let (mut icons, mut ctx) = started(&config(vec![apps], None)).await;
        let ask = AppIcon {
            app_id: "wine-notepad.desktop".to_owned(),
            size: Length(3.0),
            window_scale: 2.0,
        };
        ctx.set_needs(&asking([ask.clone()]));
        icons.load(&Request::AppIcon(ask.clone()), &mut ctx);
        Ctx::settle(&mut icons, &mut ctx).await.unwrap();
        assert_eq!(size_of(&ctx, &ask), Some((5, 5)));
    }
}
