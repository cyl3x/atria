//! What the `Privacy` global shows: the view types its `.slint` file is generated from, and the
//! projection from the published [`AudioState`] onto them.

use std::time::UNIX_EPOCH;

use atria_core::definition::{Project, Shape, View};

use crate::AudioState;
use crate::state::{Use, UseKind};

/// An application using a microphone, a camera or a screen capture.
#[derive(Debug, Clone, PartialEq, Shape)]
pub struct PrivacyUse {
    /// The capture stream's node, as a string: it stays while the stream exists, and is the `id`
    /// of the `AudioStream` of a microphone capture.
    pub id: String,
    /// What is captured.
    pub kind: UseKind,
    /// The application's name, such as `Firefox`: what receives the capture, so a shared screen
    /// names the application it is shared with, never the portal.
    pub app: String,
    /// What `Icons.app-icon` takes to find the application's icon: its Flatpak application id when
    /// it runs in a sandbox, else its name in lower case. Never empty; an id with no desktop entry
    /// gets `Icons.app-icon`'s fallback glyph.
    pub app_id: String,
    /// The source's description, such as `Built-in Microphone`; empty for a screen.
    pub device: String,
    /// When the capture began, as seconds since the Unix epoch (as `Clock.now`): the moment the
    /// service first saw the stream linked, which for a capture already running when the service
    /// started, or restarted, is that start.
    pub start: f64,
}

/// The applications capturing a microphone, a camera or a screen right now, from the audio service
/// on PipeWire. It costs nothing beyond that service, and nothing is switched on or off for it.
///
/// A capture counts while a capture stream is linked to a source, so a stream that is paused still
/// shows. It can't show a program that reads the screen or the camera without PipeWire (`grim`,
/// `wf-recorder`, a program that opens `/dev/video0` itself), and nothing while PipeWire is
/// absent. For a program that talks the `PulseAudio` protocol, `app` is its own name, and `app-id`
/// its name in lower case.
#[derive(Debug, Clone, Default, PartialEq, View)]
#[view(
    global = "Privacy",
    availability,
    available_doc = "Whether the service reaches PipeWire; `uses` is empty while it doesn't."
)]
pub struct PrivacyView {
    /// The captures in use, oldest first; a row's `id` stays while its stream exists. A config
    /// asks `Lists` for what it needs, such as any camera. The capture side of a loopback, a
    /// filter chain or an echo canceller is no row while an application records the source it
    /// feeds: that application is the use, with the device it records from.
    #[view(key = id)]
    pub uses: Vec<PrivacyUse>,
}

impl Project<AudioState> for PrivacyView {
    fn project(state: &AudioState, (): &()) -> Self {
        Self {
            uses: state.uses.iter().map(used).collect(),
        }
    }
}

fn used(used: &Use) -> PrivacyUse {
    PrivacyUse {
        id: used.id.0.to_string(),
        kind: used.kind,
        app: used.app.clone(),
        app_id: used.app_id.clone(),
        device: used.device.clone(),
        start: used
            .started_at
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |started_at| started_at.as_secs_f64()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::NodeId;

    fn used(id: u32, kind: UseKind, device: &str, seconds: u64) -> Use {
        Use {
            id: NodeId(id),
            kind,
            app: "Firefox".into(),
            app_id: "org.mozilla.firefox".into(),
            pid: Some(4000),
            device: device.into(),
            started_at: UNIX_EPOCH + Duration::from_secs(seconds),
        }
    }

    fn state() -> AudioState {
        AudioState {
            uses: vec![
                used(
                    51,
                    UseKind::Microphone,
                    "Built-in Microphone",
                    1_700_000_000,
                ),
                used(72, UseKind::Screen, "", 1_700_000_050),
            ],
            ..AudioState::default()
        }
    }

    fn project(state: &AudioState) -> PrivacyView {
        PrivacyView::project(state, &())
    }

    #[test]
    fn the_rows_map_one_to_one_in_order_with_their_ids() {
        let view = project(&state());
        let ids: Vec<_> = view.uses.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["51", "72"]);
        assert_eq!(view.uses[0].kind, UseKind::Microphone);
        assert_eq!(view.uses[0].app, "Firefox");
        assert_eq!(view.uses[0].app_id, "org.mozilla.firefox");
        assert_eq!(view.uses[0].device, "Built-in Microphone");
        assert_eq!(view.uses[1].kind, UseKind::Screen);
        assert_eq!(view.uses[1].device, "");
    }

    #[test]
    fn since_is_seconds_since_the_epoch() {
        let view = project(&state());
        assert!((view.uses[0].start - 1_700_000_000.0).abs() < 1e-6);
        let mut before_the_epoch = state();
        before_the_epoch.uses[0].started_at = SystemTime::UNIX_EPOCH - Duration::from_secs(1);
        assert!(view.uses[1].start > view.uses[0].start);
        assert!(
            project(&before_the_epoch).uses[0].start.abs() < f64::EPSILON,
            "a time before the epoch is 0, not an error"
        );
    }

    #[test]
    fn nothing_captures_when_the_state_lists_nothing() {
        assert_eq!(project(&AudioState::default()).uses, []);
    }
}
