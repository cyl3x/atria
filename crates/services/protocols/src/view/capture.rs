//! The `Capture` global: previews of outputs and windows as the answers of asks, and stills kept
//! by name that can be saved or copied.

use std::time::Duration;

use atria_core::definition::{Action, Color, Context, Length, Project, Query, Shape, View};
use atria_core::{Cached, Image, ImageAnswer, ImageCache, UnavailableReason};

use crate::ProtocolsState;
use crate::state::{CaptureTarget, OutputId, Region, ToplevelId};

/// What a capture is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Shape)]
pub enum CaptureKind {
    /// All of an output; the target's `name` is the output's name, such as `DP-1`.
    Output,
    /// One window; the target's `id` is a window's `id`, as `Capture.windows` and
    /// `Compositor.windows` have it.
    Toplevel,
}

/// An output or a window.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
#[shape(name = "CaptureTarget")]
pub struct CaptureTargetRef {
    /// Whether the target is an output or a window.
    pub kind: CaptureKind,
    /// The output's name, or the window's `id`.
    pub id: String,
}

impl From<&CaptureTargetRef> for CaptureTarget {
    fn from(target: &CaptureTargetRef) -> Self {
        match target.kind {
            CaptureKind::Output => Self::Output(OutputId(target.id.clone())),
            CaptureKind::Toplevel => Self::Toplevel(ToplevelId(target.id.clone())),
        }
    }
}

impl From<CaptureTargetRef> for CaptureTarget {
    fn from(target: CaptureTargetRef) -> Self {
        Self::from(&target)
    }
}

/// Pictures of the screen from the compositor's capture protocols, on any compositor that has
/// `ext-image-copy-capture-v1` (outputs also through `wlr-screencopy`), from the protocols
/// service.
///
/// Capturing is the compositor's privileged protocol, which a shell running as the user's own
/// service may use. Pixels stay in memory and reach a file or the clipboard only through the
/// actions below; nothing is captured while no counting window asks for it, and the pictures are
/// dropped when none does. A window that calls `save` and then hides keeps counting what it read
/// until the service is done, so the still is held until the file is written and a `changed`
/// handler on `save-attempt().status` still hears it end.
///
/// A still has a name the config picks, and every action names its still: `capture("shot", …)`,
/// then `save("shot", …)`. Stills of different names live side by side.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Capture",
    availability,
    context = CaptureImages,
    available_doc = "Whether the service reaches the compositor and the compositor has a capture protocol; `availability` is `not-supported` when it hasn't. The rest is empty while it isn't."
)]
pub struct CaptureView {
    /// Whether windows can be captured: only compositors with `ext-image-copy-capture-v1` can.
    pub windows_supported: bool,
    /// What a screen-share chooser lists: the windows a capture can target, most recently
    /// activated first. A window the compositor gives no `ext-foreign-toplevel-list`
    /// identifier is left out, and the list is empty while `windows-supported` is false. Rows keep
    /// their place by `id`.
    #[view(key = id, watched)]
    pub windows: Vec<CaptureWindow>,
    /// The file the latest save wrote; empty until there was one.
    pub saved_path: String,
    /// The square of pixels around the point of the latest `sample-at`, transparent where the
    /// output ends, and the screen's changes follow into it. Empty before the first `sample-at`
    /// and without `wlr-screencopy`. A magnifier:
    ///
    /// ```slint
    /// Image { source: Capture.sample; image-rendering: pixelated; width: 110px; height: 110px; }
    /// ```
    ///
    /// At a fractional scale the output's last row and column may be out of reach: they are
    /// transparent. The cursor is not in it, unless the compositor draws it into frames (a software cursor):
    /// hide it over the overlay with `mouse-cursor: none`. A frame is taken at every change of the
    /// output while a window reads it; pixels equal to the last ones update nothing.
    #[view(watched)]
    pub sample: Image,
    /// The colour of the centre pixel of `sample`: the pixel under the point, transparent when
    /// that pixel is off the output. Followed as `sample` is.
    #[view(watched)]
    pub sample_color: Color,
}

/// What the view of `Capture` shares on the UI thread: the picture of the sample, made once while
/// the same pixels come.
#[derive(Debug)]
pub struct CaptureImages {
    sample: ImageCache<()>,
}

impl Default for CaptureImages {
    fn default() -> Self {
        Self {
            sample: ImageCache::new("capture sample"),
        }
    }
}

impl Context for CaptureImages {
    fn caches(&self, each: &mut dyn FnMut(&dyn Cached)) {
        each(&self.sample);
    }
}

/// A window a capture can target.
#[derive(Debug, Clone, PartialEq, Eq, Shape)]
pub struct CaptureWindow {
    /// What `CaptureTarget.id` takes, and what the portal takes for a window: the window's
    /// `ext-foreign-toplevel-list` identifier, unchanged while the window exists.
    pub id: String,
    /// The application's id; empty when the window has none.
    pub app_id: String,
    /// Its title.
    pub title: String,
}

impl Project<ProtocolsState> for CaptureView {
    fn project(state: &ProtocolsState, images: &CaptureImages) -> Self {
        let capture = &state.capture;
        Self {
            sample: Image(
                capture
                    .sample
                    .as_ref()
                    .map(|pixels| images.sample.picture((), pixels)),
            ),
            sample_color: capture
                .sample
                .as_ref()
                .map(crate::sample::centre_color)
                .unwrap_or_default(),
            windows_supported: capture.toplevels_supported,
            windows: if capture.toplevels_supported && state.toplevels.identified {
                state
                    .toplevels
                    .toplevels
                    .iter()
                    .map(|window| CaptureWindow {
                        id: window.id.0.clone(),
                        app_id: window.app_id.clone(),
                        title: window.title.clone(),
                    })
                    .collect()
            } else {
                Vec::new()
            },
            saved_path: capture
                .saved
                .as_ref()
                .map_or_else(String::new, |path| path.display().to_string()),
        }
    }

    fn unavailable(state: &ProtocolsState) -> Option<UnavailableReason> {
        super::needs_protocol(state.capture.supported)
    }
}

/// A picture of an output or a window, scaled down to fit a box of `width` by `height`, never
/// enlarged.
///
/// It is taken once, when first asked for. The box is in logical pixels, so the picture has the
/// asking window's scale times as many pixels. It is empty until the first frame arrives, and for
/// a target that is gone or can't be captured. A larger box asked for by any other preview makes
/// the pictures that large.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct Preview {
    /// What to show.
    pub target: CaptureTargetRef,
    /// The widest the picture is, in logical pixels.
    pub width: Length,
    /// The tallest the picture is, in logical pixels.
    pub height: Length,
    /// The scale of the window that asks, which the runtime fills in.
    #[query(window_scale)]
    pub window_scale: f32,
}

/// As `preview`, and taken again once per `interval` while it is asked for: a chooser keeps the
/// tile under the pointer live and the rest still. Never faster than every 100 ms; an interval of 0
/// takes one picture, as `preview` does. A target that is asked for with `preview` as well is live
/// too. Across windows, the shortest interval counts.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct PreviewEvery {
    /// What to show.
    pub target: CaptureTargetRef,
    /// The widest the picture is, in logical pixels.
    pub width: Length,
    /// The tallest the picture is, in logical pixels.
    pub height: Length,
    /// How often it is taken again.
    pub interval: Duration,
    /// The scale of the window that asks, which the runtime fills in.
    #[query(window_scale)]
    pub window_scale: f32,
}

/// What an ask of a preview wants of the capture: the target and the size in pixels.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Wanted {
    pub(crate) target: CaptureTarget,
    pub(crate) pixels: (u32, u32),
    pub(crate) every: Option<Duration>,
}

impl Preview {
    pub(crate) fn wanted(&self) -> Wanted {
        Wanted {
            target: (&self.target).into(),
            pixels: pixels(self.width, self.height, self.window_scale),
            every: None,
        }
    }
}

impl PreviewEvery {
    pub(crate) fn wanted(&self) -> Wanted {
        Wanted {
            target: (&self.target).into(),
            pixels: pixels(self.width, self.height, self.window_scale),
            every: (!self.interval.is_zero()).then_some(self.interval),
        }
    }
}

/// A box of logical pixels at `scale`, in whole pixels of at least 1 and within 8192.
fn pixels(width: Length, height: Length, scale: f32) -> (u32, u32) {
    let side = |length: Length| {
        let pixels = (length.0 * f64::from(scale)).ceil();
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the range is checked: a NaN or a negative length is 1"
        )]
        if pixels >= 1.0 {
            pixels.min(8192.0) as u32
        } else {
            1
        }
    };
    (side(width), side(height))
}

/// The still `name`: the whole of its source at the source's resolution, which is the output's
/// pixels (3840 by 2160 for a 1920 by 1080 output at scale 2). Read its size from the picture,
/// `still(name).width` and `.height`, which every region is in.
///
/// It is empty until the still exists, and after it is discarded. A counting window that asks for
/// it keeps it: the still is dropped when no window asks any more, unless a `capture` of it is
/// held until `discard`.
#[derive(Debug, Clone, PartialEq, Query)]
#[query(answer = ImageAnswer)]
pub struct Still {
    /// The name the still was captured under.
    pub name: String,
}

/// Moves the point `sample` and `sample-color` are taken at: the pixel (`x`, `y`) of the output
/// `output`, with a square of `size` pixels around it.
///
/// The point is in the output's pixels, as every region of a still is: the pointer's logical
/// position times `Screen.scale`, which is 0 until `output-known`. `size` is cut to 1 through 64.
/// A newer call replaces one that waits, whichever its output. The point is kept while no window
/// reads the sample.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(setter, target = none)]
pub struct SampleAt {
    /// The output's name, as `Screen.name`.
    pub output: String,
    /// The column, in the output's pixels.
    pub x: i32,
    /// The row, in the output's pixels.
    pub y: i32,
    /// The side of the square, in pixels.
    pub size: i32,
}

/// Captures the target at its full resolution as the still `name`, replacing the earlier still of
/// that name once the new one is in.
///
/// A still costs 4 bytes a pixel of its source, held twice while shown, until `discard(name)` or
/// until no window asks for `still(name)` any more after one did. Freezing every output holds one
/// still each, named by its output:
///
/// ```slint
/// Capture.capture("freeze-" + Screen.name, { kind: CaptureKind.output, id: Screen.name });
/// ```
///
/// Captures run one at a time, in the order of the calls; a capture of a name that waits is
/// replaced by a newer one of the name. Its attempt (`capture-attempt`, the latest call's) is
/// `busy` until the compositor gave the still, then `done`, or `failed`: `not-found` (the output
/// or window isn't there), `not-supported`, `compositor`, `timed-out`, or `failed` when `discard`
/// or a newer capture of the name dropped it first. It needs no read of `still(name)`, so it
/// works before the window that shows the still is shown.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command, target = none, attempt)]
pub struct Capture {
    /// The name the still is kept under.
    pub name: String,
    /// What to capture.
    pub target: CaptureTargetRef,
}

/// Writes the whole still `name` to the path as a PNG that only its owner can read.
///
/// A file there is replaced, and a symlink there is replaced, not followed. Missing directories on
/// the way are created. A leading `~/` is the home directory. This and `save-region` are the only
/// places pixels are written to.
///
/// Its attempt (`save-attempt`, which `save-region` feeds too) is `busy` until the file is
/// written, then `done` (`saved-path` is the file), or `failed`: `write` (the reason is in the
/// detail) or `not-ready` (no such still, or a newer one is on its way). A failed save leaves the
/// still where it was.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command, target = none, attempt)]
pub struct Save {
    /// The still to write.
    pub name: String,
    /// Where the file goes.
    pub path: String,
}

/// As `save`, for a rectangle of the still, cut to the still; it reports on `save-attempt`. A
/// rectangle with nothing left of it fails `write`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command, reports = Save)]
pub struct SaveRegion {
    /// The still to write.
    pub name: String,
    /// Where the file goes.
    pub path: String,
    /// The part of the still.
    pub region: Region,
}

/// Makes the whole still `name` the clipboard's selection as `image/png`.
///
/// It needs no read of `Clipboard`. The service serves the picture until another client copies
/// something, as for `Clipboard.set-text`, even after the window and the still are gone. Its
/// attempt (`copy-attempt`, which `copy-region` feeds too) is `busy` until the clipboard has it,
/// then `done`, or `failed`: `write`, `not-ready`, or `failed` when a newer copy took its place.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command, target = none, attempt)]
pub struct Copy {
    /// The still to copy.
    pub name: String,
}

/// As `copy`, for a rectangle of the still; it reports on `copy-attempt`. A rectangle with
/// nothing left of it fails `write`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command, reports = Copy)]
pub struct CopyRegion {
    /// The still to copy.
    pub name: String,
    /// The part of the still.
    pub region: Region,
}

/// Drops the still `name`.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(command)]
pub struct Discard {
    /// The still to drop.
    pub name: String,
}

/// `path` with a leading `~/` replaced by `home`: a config can't know the home directory, and a
/// screenshot belongs in the user's pictures, not in a directory everyone writes to. Without a
/// `home` the path stays as given.
pub(crate) fn in_home(path: &str, home: Option<std::ffi::OsString>) -> std::path::PathBuf {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) if !home.is_empty() => std::path::PathBuf::from(home).join(rest),
        _ => std::path::PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use atria_core::Pixels;

    use super::*;

    #[test]
    fn a_box_is_scaled_to_the_asking_window_and_bounded() {
        assert_eq!(pixels(Length(160.0), Length(90.0), 2.0), (320, 180));
        assert_eq!(pixels(Length(100.5), Length(1.0), 1.0), (101, 1));
        assert_eq!(pixels(Length(-3.0), Length(f64::NAN), 2.0), (1, 1));
        assert_eq!(pixels(Length(1e9), Length(1.0), 1.0), (8192, 1));
    }

    #[test]
    fn a_live_ask_is_a_preview_with_an_interval() {
        let target = CaptureTargetRef {
            kind: CaptureKind::Toplevel,
            id: "abc".into(),
        };
        let ask = PreviewEvery {
            target,
            width: Length(10.0),
            height: Length(10.0),
            interval: Duration::from_millis(500),
            window_scale: 1.0,
        };
        let wanted = ask.wanted();
        assert_eq!(
            wanted.target,
            CaptureTarget::Toplevel(ToplevelId("abc".into()))
        );
        assert_eq!(wanted.every, Some(Duration::from_millis(500)));
        let still = PreviewEvery {
            interval: Duration::ZERO,
            ..ask
        };
        assert_eq!(still.wanted().every, None);
    }

    fn windows_state(supported: bool, identified: bool) -> ProtocolsState {
        let window = |id: &str, title: &str| crate::Toplevel {
            id: ToplevelId(id.into()),
            app_id: format!("app-{id}"),
            title: title.into(),
            output: None,
            activated: false,
            fullscreen: false,
            maximized: false,
            minimized: true,
            controllable: false,
        };
        ProtocolsState {
            capture: std::sync::Arc::new(crate::CaptureState {
                supported: Some(true),
                toplevels_supported: supported,
                ..crate::CaptureState::default()
            }),
            toplevels: std::sync::Arc::new(crate::ToplevelsState {
                supported: Some(true),
                identified,
                focused_output: None,
                toplevels: vec![window("b", "second"), window("a", "first")],
            }),
            ..ProtocolsState::default()
        }
    }

    #[test]
    fn the_windows_are_the_capturable_ones_in_the_order_of_the_book() {
        let view = CaptureView::project(&windows_state(true, true), &CaptureImages::default());
        let listed: Vec<_> = view
            .windows
            .iter()
            .map(|window| {
                (
                    window.id.as_str(),
                    window.app_id.as_str(),
                    window.title.as_str(),
                )
            })
            .collect();
        assert_eq!(listed, [("b", "app-b", "second"), ("a", "app-a", "first")]);
    }

    #[test]
    fn no_window_is_listed_without_an_identifier_or_without_window_capture() {
        for (supported, identified) in [(true, false), (false, true), (false, false)] {
            let view = CaptureView::project(
                &windows_state(supported, identified),
                &CaptureImages::default(),
            );
            assert_eq!(
                view.windows,
                [],
                "supported {supported}, identified {identified}"
            );
        }
    }

    #[test]
    fn the_sample_and_its_colour_are_projected_from_one_set_of_pixels() {
        let pixels = Pixels::new(
            3,
            3,
            &[
                [0, 0, 0, 0].repeat(4),
                vec![50, 100, 150, 255],
                [0, 0, 0, 0].repeat(4),
            ]
            .concat(),
        )
        .unwrap();
        let state = ProtocolsState {
            capture: std::sync::Arc::new(crate::CaptureState {
                sample: Some(pixels.clone()),
                ..crate::CaptureState::default()
            }),
            ..ProtocolsState::default()
        };
        let images = CaptureImages::default();

        let view = CaptureView::project(&state, &images);

        let picture = view.sample.0.as_ref().expect("a picture");
        assert_eq!(picture.size(), (3, 3));
        assert_eq!(
            view.sample_color,
            Color {
                red: 50,
                green: 100,
                blue: 150,
                alpha: 255
            }
        );
        assert_eq!(
            CaptureView::project(&state, &images).sample,
            view.sample,
            "the same pixels are the same picture"
        );
        let empty = CaptureView::project(&ProtocolsState::default(), &images);
        assert_eq!(
            (empty.sample, empty.sample_color),
            (Image(None), Color::default())
        );
    }

    #[test]
    fn a_leading_tilde_is_the_home_directory() {
        let home = || Some(std::ffi::OsString::from("/home/user"));
        assert_eq!(
            in_home("~/Pictures/a.png", home()),
            PathBuf::from("/home/user/Pictures/a.png")
        );
        for path in ["/tmp/a.png", "~a.png", "a/~/b.png", "~"] {
            assert_eq!(in_home(path, home()), PathBuf::from(path));
        }
        assert_eq!(in_home("~/a.png", None), PathBuf::from("~/a.png"));
    }
}
