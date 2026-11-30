//! The window's placement as the config declares it: the `Placement` global the library's window
//! types fill, decoded into the framework's [`Placement`].

use atria_framework::{Placement, WindowRole};
use atria_wayland::{
    Anchor, BlurRegion, Decorations, ExclusiveZone, KeyboardInteractivity, Layer, LayerConfig,
    Margins, Rect,
};
use slint::Model;
use slint_interpreter::{ComponentInstance, Value};

use std::time::Duration;

use super::field;

/// The window's placement, from the `Placement` global its `LayerWindow`, `NormalWindow` or
/// `LockWindow` filled; `None` when the component is none of them.
pub(super) fn read_placement(instance: &ComponentInstance) -> Option<Placement> {
    let get = |property| instance.get_global_property("Placement", property).ok();
    let namespace = match get("namespace")? {
        Value::String(namespace) if !namespace.is_empty() => namespace.to_string(),
        _ => return None,
    };
    let anchors = get("anchors");
    let anchored = |edge| {
        anchors.as_ref().and_then(|anchors| field(anchors, edge)) == Some(&Value::Bool(true))
    };
    let layer = LayerConfig {
        namespace,
        layer: decoded(&LAYERS, get("layer")).unwrap_or(Layer::Top),
        anchor: Anchor {
            top: anchored("top"),
            bottom: anchored("bottom"),
            left: anchored("left"),
            right: anchored("right"),
        },
        margins: {
            let margins = get("margins");
            let margin = |edge| pixels(margins.as_ref().and_then(|margins| field(margins, edge)));
            Margins {
                top: margin("top"),
                right: margin("right"),
                bottom: margin("bottom"),
                left: margin("left"),
            }
        },
        exclusive_zone: decoded(&EXCLUSIVE_ZONES, get("exclusive-zone")).map_or(
            ExclusiveZone::Respect,
            |zone| {
                zone(
                    pixels(get("exclusive-size").as_ref())
                        .try_into()
                        .unwrap_or(0),
                )
            },
        ),
        keyboard: decoded(&KEYBOARD_FOCUS, get("keyboard-focus"))
            .unwrap_or(KeyboardInteractivity::None),
        output: match get("output") {
            Some(Value::String(output)) if !output.is_empty() => Some(output.to_string()),
            _ => None,
        },
    };
    let per_output = matches!(get("per-output"), Some(Value::Bool(true)));
    let starts_hidden = matches!(get("starts-hidden"), Some(Value::Bool(true)));
    let input = match decoded(&POINTER_INPUTS, get("pointer-input")).unwrap_or(Pointer::All) {
        Pointer::All => None,
        Pointer::None => Some(Vec::new()),
        Pointer::Regions => Some(match get("pointer-regions") {
            Some(Value::Model(regions)) => regions
                .iter()
                .map(|region| {
                    let side = |name| pixels(field(&region, name));
                    Rect {
                        x: side("x"),
                        y: side("y"),
                        width: side("width").try_into().unwrap_or(0),
                        height: side("height").try_into().unwrap_or(0),
                    }
                })
                .collect(),
            _ => Vec::new(),
        }),
    };
    let blur = blur_regions(get("blur-regions"));
    let role = if matches!(get("logic"), Some(Value::Bool(true))) {
        WindowRole::Logic
    } else if matches!(get("lock"), Some(Value::Bool(true))) {
        WindowRole::Lock
    } else if matches!(get("normal"), Some(Value::Bool(true))) {
        WindowRole::Normal {
            floating: matches!(get("floating"), Some(Value::Bool(true))),
            decorations: decoded(&DECORATIONS, get("decorations")).unwrap_or(Decorations::Client),
        }
    } else {
        WindowRole::Layer
    };
    Some(Placement {
        layer,
        per_output,
        starts_hidden,
        input,
        blur,
        inhibit_idle: matches!(get("inhibit-idle"), Some(Value::Bool(true))),
        linger: duration(get("linger").as_ref()),
        hide_after: duration(get("hide-after").as_ref()),
        reveal_edge: pixels(get("reveal-edge").as_ref()).try_into().unwrap_or(0),
        group: match get("group") {
            Some(Value::String(group)) => group.to_string(),
            _ => String::new(),
        },
        role,
    })
}

/// The `blur-regions` a window declares; none for anything but a list.
fn blur_regions(value: Option<Value>) -> Vec<BlurRegion> {
    let Some(Value::Model(regions)) = value else {
        return Vec::new();
    };
    regions
        .iter()
        .map(|region| {
            let side = |name| pixels(field(&region, name));
            let unsigned = |name| side(name).try_into().unwrap_or(0);
            BlurRegion {
                rect: Rect {
                    x: side("x"),
                    y: side("y"),
                    width: unsigned("width"),
                    height: unsigned("height"),
                },
                radius: unsigned("radius"),
            }
        })
        .collect()
}

/// A `duration` property's value; zero for anything but a positive number.
pub(super) fn duration(value: Option<&Value>) -> Duration {
    match value {
        Some(Value::Number(millis)) if millis.is_finite() && *millis > 0.0 => {
            Duration::try_from_secs_f64(*millis / 1000.0).unwrap_or(Duration::MAX)
        }
        _ => Duration::ZERO,
    }
}

/// A length from Slint, in logical pixels, as whole pixels; 0 for anything else.
fn pixels(value: Option<&Value>) -> i32 {
    match value {
        Some(Value::Number(pixels)) if pixels.is_finite() => whole_pixels(*pixels),
        _ => 0,
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "rounded and clamped to i32 first"
)]
pub(super) fn whole_pixels(pixels: f64) -> i32 {
    pixels
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// What `value`, a variant of a library enum, means in `table`; `None` for anything else, a
/// variant the table lacks included. The tables below are checked against the library by
/// `the_runtime_decodes_the_library_as_it_is_declared`.
pub(crate) fn decoded<T: Copy>(table: &[(&str, T)], value: Option<Value>) -> Option<T> {
    let Value::EnumerationValue(_, name) = value? else {
        return None;
    };
    table
        .iter()
        .find(|(variant, _)| *variant == name)
        .map(|&(_, meaning)| meaning)
}

/// `Layer`.
pub(super) const LAYERS: [(&str, Layer); 4] = [
    ("top", Layer::Top),
    ("overlay", Layer::Overlay),
    ("bottom", Layer::Bottom),
    ("background", Layer::Background),
];

/// What an `ExclusiveZone` is for an `exclusive-size`.
pub(super) type Zone = fn(u32) -> ExclusiveZone;

/// `ExclusiveZone`.
pub(super) const EXCLUSIVE_ZONES: [(&str, Zone); 4] = [
    ("respect", |_| ExclusiveZone::Respect),
    ("ignore", |_| ExclusiveZone::Ignore),
    ("auto", |_| ExclusiveZone::Auto),
    ("reserve", ExclusiveZone::Reserve),
];

/// `KeyboardFocus`.
pub(super) const KEYBOARD_FOCUS: [(&str, KeyboardInteractivity); 3] = [
    ("none", KeyboardInteractivity::None),
    ("exclusive", KeyboardInteractivity::Exclusive),
    ("on-click", KeyboardInteractivity::OnDemand),
];

/// `PointerInput`: which parts of a window take the pointer.
#[derive(Clone, Copy)]
pub(super) enum Pointer {
    All,
    None,
    Regions,
}

pub(super) const POINTER_INPUTS: [(&str, Pointer); 3] = [
    ("all", Pointer::All),
    ("none", Pointer::None),
    ("regions", Pointer::Regions),
];

/// `Decorations`.
pub(super) const DECORATIONS: [(&str, Decorations); 2] = [
    ("client", Decorations::Client),
    ("server", Decorations::Server),
];

/// `CloseResponse`.
pub(super) const CLOSE_RESPONSES: [(&str, slint::CloseRequestResponse); 2] = [
    ("hide", slint::CloseRequestResponse::HideWindow),
    ("keep", slint::CloseRequestResponse::KeepWindowShown),
];
