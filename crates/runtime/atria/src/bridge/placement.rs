//! The window's placement as the config declares it: the `Placement` global the library's window
//! types fill, decoded into the framework's [`Placement`].

use atria_framework::{Input, Placement, WindowRole};
use atria_wayland::{
    Anchor, Decorations, ExclusiveZone, KeyboardInteractivity, Layer, LayerConfig, Margins,
};
use slint::ComponentHandle as _;
use slint_interpreter::{ComponentInstance, Value};

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use super::field;

/// The window's placement, from the `Placement` global its `LayerWindow`, `NormalWindow` or
/// `LockWindow` filled; `None` when the component is none of them.
pub(super) fn read_placement(instance: &ComponentInstance) -> Option<Placement> {
    placement_from(|property| instance.get_global_property("Placement", property).ok())
}

/// The placement whose `Placement` properties `get` reads.
fn placement_from(get: impl Fn(&'static str) -> Option<Value>) -> Option<Placement> {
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
    let pointer = decoded(&POINTER_INPUTS, get("pointer-input")).unwrap_or(Pointer::All);
    let input = match pointer {
        Pointer::All => Input::All,
        Pointer::None => Input::None,
        Pointer::Regions => Input::Elements,
    };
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

/// Where a window's top left is in the compositor's layout, in logical pixels: the output's place
/// in the layout plus the window's place on it. A layer window is placed by its anchors and
/// margins, centered along an axis it isn't anchored to; any other window, whose place the
/// compositor chooses, counts from the output's top left.
pub(crate) fn layout_origin(instance: &ComponentInstance, globals: &Globals) -> (f64, f64) {
    let screen = |property| match globals.get(instance, "Screen", property) {
        Some(Value::Number(pixels)) if pixels.is_finite() => pixels,
        _ => 0.0,
    };
    let window = instance.window();
    let (width, height) = {
        let size = window.size().to_logical(window.scale_factor());
        (f64::from(size.width), f64::from(size.height))
    };
    let output = Rect {
        x: screen("x"),
        y: screen("y"),
        width: screen("width"),
        height: screen("height"),
    };
    let layer = placement_from(|property| globals.get(instance, "Placement", property))
        .filter(|placement| matches!(placement.role, WindowRole::Layer))
        .map(|placement| placement.layer);
    let (x, y) = layer.map_or((0.0, 0.0), |layer| {
        place_on_output(layer.anchor, &layer.margins, (width, height), &output)
    });
    (output.x + x, output.y + y)
}

/// Global properties of one window, each read through its handle, which the first read finds by
/// name: a lookup by name scans every global of the config, too slow for each pointer event.
#[derive(Default)]
pub(crate) struct Globals(RefCell<HashMap<(&'static str, &'static str), Option<Property>>>);

type Property = std::pin::Pin<std::rc::Rc<i_slint_core::Property<Value>>>;

impl Globals {
    /// The property's value; `None` for one the instance's globals don't have.
    fn get(
        &self,
        instance: &ComponentInstance,
        global: &'static str,
        property: &'static str,
    ) -> Option<Value> {
        let handle = self
            .0
            .borrow_mut()
            .entry((global, property))
            .or_insert_with(|| instance.global_property_handle(global, property))
            .clone()?;
        Some(handle.as_ref().get())
    }
}

/// An output's rectangle in the layout.
pub(crate) struct Rect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

/// The top left of a layer surface of `size` on `output`, from the output's top left.
pub(crate) fn place_on_output(
    anchor: Anchor,
    margins: &Margins,
    size: (f64, f64),
    output: &Rect,
) -> (f64, f64) {
    let axis =
        |near: bool, far: bool, near_margin: i32, far_margin: i32, space: f64, size: f64| match (
            near, far,
        ) {
            (true, _) => f64::from(near_margin),
            (false, true) => space - f64::from(far_margin) - size,
            (false, false) => (space - size) / 2.0,
        };
    (
        axis(
            anchor.left,
            anchor.right,
            margins.left,
            margins.right,
            output.width,
            size.0,
        ),
        axis(
            anchor.top,
            anchor.bottom,
            margins.top,
            margins.bottom,
            output.height,
            size.1,
        ),
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    const OUTPUT: Rect = Rect {
        x: 0.0,
        y: 0.0,
        width: 1000.0,
        height: 600.0,
    };

    fn anchored(edges: &str) -> Anchor {
        let has = |edge| edges.contains(edge);
        Anchor {
            top: has("t"),
            bottom: has("b"),
            left: has("l"),
            right: has("r"),
        }
    }

    fn margins() -> Margins {
        Margins {
            top: 1,
            right: 2,
            bottom: 3,
            left: 4,
        }
    }

    #[test]
    fn a_layer_window_sits_at_its_anchors_and_margins_and_is_centered_where_it_has_none() {
        let size = (100.0, 40.0);
        let at = |anchor| place_on_output(anchor, &margins(), size, &OUTPUT);
        assert_eq!(at(anchored("tl")), (4.0, 1.0));
        assert_eq!(at(anchored("br")), (898.0, 557.0));
        assert_eq!(at(anchored("")), (450.0, 280.0));
        assert_eq!(at(anchored("t")), (450.0, 1.0));
        // stretched along the top, the left margin starts it
        assert_eq!(at(anchored("tlr")), (4.0, 1.0));
    }
}
