//! A small service on the actor runtime, to learn from: a backlight whose backend reports changes
//! and takes writes slowly. It shows the parts every service has (a view of its state, an action,
//! an activity a window places; `start`; `work`; the handlers, plain `fn`s here) and the three
//! ways to test them: a handler called as a plain method, `work` as a table, and the actor
//! running against a fake backend.

use std::convert::Infallible;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use atria_core::actor::{Ctx, Needs, Service, Surface, Work};
use atria_core::definition::{Action, Activity, Project, View};
use atria_core::runtime::Local;
use tokio::sync::mpsc;
use tokio::task::LocalSet;
use tokio::time::{sleep, timeout};

/// The backend, as a service would reach it through a sysfs directory or a D-Bus proxy. A fake
/// here: the test changes it by hand, and it reports every change.
#[derive(Debug, Default)]
struct Backlight {
    raw: AtomicU32,
    watchers: Mutex<Vec<mpsc::UnboundedSender<()>>>,
}

impl Backlight {
    const MAX: u32 = 1000;

    fn watch(&self) -> mpsc::UnboundedReceiver<()> {
        let (sender, changes) = mpsc::unbounded_channel();
        self.watchers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(sender);
        changes
    }

    fn set(&self, raw: u32) {
        self.raw.store(raw, Ordering::SeqCst);
        for watcher in self
            .watchers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            // a watcher that is gone stopped caring
            let _gone = watcher.send(());
        }
    }

    /// A slow peer: the write lands after a while.
    async fn write(self: Arc<Self>, raw: u32) {
        sleep(Duration::from_millis(50)).await;
        self.set(raw);
    }
}

/// What the service publishes: absolute values, read from the backend, never patched.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Level {
    percent: u32,
}

/// The screen's backlight.
#[derive(Debug, Default, PartialEq, View)]
#[view(global = "Brightness")]
struct BrightnessView {
    /// How bright the screen is, 0 to 100.
    percent: u32,
}

impl Project<Level> for BrightnessView {
    fn project(level: &Level, (): &()) -> Self {
        Self {
            percent: level.percent,
        }
    }
}

/// Sets how bright the screen is, 0 to 100. A newer one replaces one that waits, as a slider
/// sends them.
#[derive(Debug, Action)]
#[action(setter, target = none)]
struct SetPercent {
    /// The new level.
    percent: u32,
}

/// Reads the level every 100 ms while it exists, for a window that shows it as it fades.
#[derive(Debug, Clone, Default, PartialEq, Activity)]
struct BrightnessFade;

/// The service: what one run holds.
struct Brightness {
    backlight: Arc<Backlight>,
    changes: mpsc::UnboundedReceiver<()>,
}

impl Service for Brightness {
    const NAME: &'static str = "brightness";
    type Config = Arc<Backlight>;
    type State = Level;
    type Error = Infallible;

    fn surface(surface: &mut Surface<Self>) {
        surface
            .global::<BrightnessView>()
            .action(Self::set_percent)
            .activity::<BrightnessFade>();
    }

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "a real backend is connected here"
    )]
    async fn start(backlight: &Arc<Backlight>, ctx: &mut Ctx<Self>) -> Result<Self, Infallible> {
        // watch first, then read: a change in between is not missed
        let service = Self {
            backlight: Arc::clone(backlight),
            changes: backlight.watch(),
        };
        ctx.publish(service.read());
        Ok(service)
    }

    fn work(&self, needs: &Needs<Self>) -> Work<Self> {
        let mut work = Work::new();
        work.events("changes", |service| &mut service.changes, Self::changed);
        if needs.placed::<BrightnessFade>().is_some() {
            work.every("fade", Duration::from_millis(100), Self::sample);
        }
        work
    }
}

impl Brightness {
    /// The write goes out on a task of its own, ordered with the writes before it, and the
    /// change it causes confirms it.
    fn set_percent(&mut self, SetPercent { percent }: SetPercent, ctx: &mut Ctx<Self>) {
        let raw = percent.min(100) * Backlight::MAX / 100;
        ctx.detach_in((), Arc::clone(&self.backlight).write(raw));
    }
}

impl Brightness {
    fn read(&self) -> Level {
        let raw = self.backlight.raw.load(Ordering::SeqCst);
        Level {
            percent: raw * 100 / Backlight::MAX,
        }
    }

    /// The backend changed: read it again and publish.
    fn changed(&mut self, (): (), ctx: &mut Ctx<Self>) {
        ctx.publish(self.read());
    }

    /// While a window shows the level as it fades, read it every 100 ms as well.
    fn sample(&mut self, ctx: &mut Ctx<Self>) {
        ctx.publish(self.read());
    }
}

#[tokio::test]
async fn a_handler_is_a_plain_method() {
    let backlight = Arc::new(Backlight::default());
    let mut ctx = Ctx::detached();
    let mut service = Brightness::start(&backlight, &mut ctx).await.unwrap();
    service.set_percent(SetPercent { percent: 40 }, &mut ctx);
    // the write goes out on its own task; settling waits for it
    Ctx::settle(&mut service, &mut ctx).await.unwrap();
    assert_eq!(backlight.raw.load(Ordering::SeqCst), 400);
    service.changed((), &mut ctx);
    assert_eq!(ctx.published(), &Level { percent: 40 });
}

#[test]
fn work_is_a_table_of_needs() {
    let backlight = Arc::new(Backlight::default());
    let service = Brightness {
        changes: backlight.watch(),
        backlight,
    };
    for (needs, expected) in [
        (Needs::default(), vec!["changes"]),
        (
            Needs::default().place(BrightnessFade),
            vec!["changes", "fade[()](100ms, ())"],
        ),
    ] {
        assert_eq!(service.work(&needs).described(), expected);
    }
}

#[tokio::test]
async fn the_service_follows_its_backend_and_writes_to_it() {
    LocalSet::new()
        .run_until(async {
            let backlight = Arc::new(Backlight::default());
            let running = Local::<Brightness>::start(Arc::clone(&backlight));
            let mut level = running.spawned.snapshot.clone();
            let until = |percent| {
                let mut level = level.clone();
                async move {
                    timeout(Duration::from_secs(10), async {
                        while level.borrow_and_update().percent != percent {
                            level.changed().await.unwrap();
                        }
                    })
                    .await
                    .unwrap();
                }
            };
            backlight.set(250);
            until(25).await;
            // a slider at its rate: the last value is where it ends
            for percent in [10, 20, 30, 90] {
                running.spawned.mailbox.act(SetPercent { percent });
            }
            until(90).await;
            assert_eq!(level.borrow_and_update().percent, 90);
            running.shutdown().await;
        })
        .await;
}
