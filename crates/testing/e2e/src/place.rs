//! Where a window sits on the screen: a layer-shell window's place is the compositor's secret,
//! estimated from what the window asked for and the output's geometry, as layer shell arranges it;
//! a normal window's is read from the compositor's own listing (sway's tree, Hyprland's clients,
//! niri's windows).
//!
//! `click`, `hover` and `tap` wait for a still target before they aim: its geometry must be the
//! same in two reads with a frame of its window between them, so a slide is waited out. A client
//! never learns where its layer surface sits, so `click` estimates it from the window's
//! `placement` and the output, reads where the pointer landed from `msg stats` and corrects a
//! miss of more than a pixel, up to three times (`Locator::click`).

use atria_ipc::{Anchors, Margins, WindowStats};
use serde_json::Value;

use crate::session::{Compositor, compositor, hyprctl_json, niri_json};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Rect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

#[derive(Clone, Debug)]
pub(crate) struct Output {
    pub(crate) name: String,
    pub(crate) focused: bool,
    pub(crate) scale: f64,
    pub(crate) powered: bool,
    rect: Rect,
}

/// The session's outputs in logical pixels, from its own compositor.
pub(crate) fn outputs() -> Result<Vec<Output>, String> {
    match compositor() {
        Compositor::Hyprland => return hyprland_outputs(),
        Compositor::Niri => return niri_outputs(),
        Compositor::Sway => {}
    }
    let json = crate::session::sway_json("get_outputs")?;
    let number = |rect: &Value, key: &str| {
        rect.get(key)
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
    };
    let parse = |output: &Value| {
        let rect = output.get("rect")?;
        Some(Output {
            name: output.get("name")?.as_str()?.to_owned(),
            focused: output.get("focused")?.as_bool()?,
            scale: output.get("scale")?.as_f64()?,
            powered: output.get("power").and_then(Value::as_bool).unwrap_or(true),
            rect: Rect {
                x: number(rect, "x")?,
                y: number(rect, "y")?,
                width: number(rect, "width")?,
                height: number(rect, "height")?,
            },
        })
    };
    let list: Vec<Output> = json
        .as_array()
        .map(|outputs| outputs.iter().filter_map(parse).collect())
        .unwrap_or_default();
    if list.is_empty() {
        return Err("sway lists no outputs".to_owned());
    }
    Ok(list)
}

/// Hyprland's monitors as outputs: a monitor's size is in physical pixels, its position in logical
/// ones.
fn hyprland_outputs() -> Result<Vec<Output>, String> {
    let json = hyprctl_json(&["monitors"])?;
    let parse = |monitor: &Value| {
        let scale = monitor.get("scale")?.as_f64()?;
        let logical = |key: &str| {
            let physical = monitor.get(key)?.as_f64()?;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a monitor's size is a few thousand pixels"
            )]
            Some((physical / scale).round() as i32)
        };
        let position = |key: &str| {
            monitor
                .get(key)
                .and_then(Value::as_i64)
                .and_then(|value| i32::try_from(value).ok())
        };
        Some(Output {
            name: monitor.get("name")?.as_str()?.to_owned(),
            focused: monitor.get("focused")?.as_bool()?,
            scale,
            powered: monitor
                .get("dpmsStatus")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            rect: Rect {
                x: position("x")?,
                y: position("y")?,
                width: logical("width")?,
                height: logical("height")?,
            },
        })
    };
    let list: Vec<Output> = json
        .as_array()
        .map(|monitors| monitors.iter().filter_map(parse).collect())
        .unwrap_or_default();
    if list.is_empty() {
        return Err("Hyprland lists no monitors".to_owned());
    }
    Ok(list)
}

/// niri's outputs, an object by name. Its one output has the focus, and niri has no power state.
fn niri_outputs() -> Result<Vec<Output>, String> {
    let json = niri_json(&["outputs"])?;
    let parse = |output: &Value| {
        let logical = output.get("logical")?;
        let number = |key: &str| {
            logical
                .get(key)
                .and_then(Value::as_i64)
                .and_then(|value| i32::try_from(value).ok())
        };
        Some(Output {
            name: output.get("name")?.as_str()?.to_owned(),
            focused: true,
            scale: logical.get("scale")?.as_f64()?,
            powered: true,
            rect: Rect {
                x: number("x")?,
                y: number("y")?,
                width: number("width")?,
                height: number("height")?,
            },
        })
    };
    let list: Vec<Output> = json
        .as_object()
        .map(|outputs| outputs.values().filter_map(parse).collect())
        .unwrap_or_default();
    if list.is_empty() {
        return Err("niri lists no outputs".to_owned());
    }
    Ok(list)
}

/// The names of every output the compositor lists, a disabled one included, which [`outputs`]
/// leaves out.
pub(crate) fn all_output_names() -> Result<Vec<String>, String> {
    if compositor() == Compositor::Niri {
        let json = niri_json(&["outputs"])?;
        return Ok(json
            .as_object()
            .map(|outputs| outputs.keys().cloned().collect())
            .unwrap_or_default());
    }
    if compositor() == Compositor::Hyprland {
        let json = hyprctl_json(&["monitors", "all"])?;
        return Ok(json
            .as_array()
            .map(|monitors| {
                monitors
                    .iter()
                    .filter_map(|monitor| Some(monitor.get("name")?.as_str()?.to_owned()))
                    .collect()
            })
            .unwrap_or_default());
    }
    let json = crate::session::sway_json("get_outputs")?;
    Ok(json
        .as_array()
        .map(|outputs| {
            outputs
                .iter()
                .filter_map(|output| Some(output.get("name")?.as_str()?.to_owned()))
                .collect()
        })
        .unwrap_or_default())
}

/// The workspace each output shows, as `(workspace, output)`, from the session's own compositor.
pub(crate) fn visible_workspaces() -> Result<Vec<(String, String)>, String> {
    if compositor() == Compositor::Niri {
        // a workspace is its index: niri renumbers them as empty ones go
        let json = niri_json(&["workspaces"])?;
        return Ok(json
            .as_array()
            .into_iter()
            .flatten()
            .filter(|workspace| workspace.get("is_active").and_then(Value::as_bool) == Some(true))
            .filter_map(|workspace| {
                Some((
                    workspace.get("idx")?.as_u64()?.to_string(),
                    workspace.get("output")?.as_str()?.to_owned(),
                ))
            })
            .collect());
    }
    if compositor() == Compositor::Hyprland {
        let json = hyprctl_json(&["monitors"])?;
        return Ok(json
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|monitor| {
                Some((
                    monitor
                        .pointer("/activeWorkspace/name")?
                        .as_str()?
                        .to_owned(),
                    monitor.get("name")?.as_str()?.to_owned(),
                ))
            })
            .collect());
    }
    let json = crate::session::sway_json("get_workspaces")?;
    let shown = |workspace: &Value| {
        if !workspace.get("visible")?.as_bool()? {
            return None;
        }
        Some((
            workspace.get("name")?.as_str()?.to_owned(),
            workspace.get("output")?.as_str()?.to_owned(),
        ))
    };
    Ok(json
        .as_array()
        .map(|workspaces| workspaces.iter().filter_map(shown).collect())
        .unwrap_or_default())
}

/// A window of the compositor's (an `xdg_toplevel`) as the compositor lists it: sway's tree,
/// Hyprland's clients or niri's windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwayWindow {
    /// Its app id.
    pub app_id: String,
    /// Its title.
    pub title: String,
    /// Whether the compositor floats it (sway's `floating_con`), not tiles it.
    pub floating: bool,
    /// Whether the compositor has the keyboard focus on it.
    pub focused: bool,
    /// Where its content's left edge is, in the output layout's logical pixels.
    pub x: i32,
    /// Where its content's top edge is.
    pub y: i32,
    /// The content's width.
    pub width: i32,
    /// The content's height.
    pub height: i32,
}

/// The first window of `app_id` in a `get_tree` answer.
fn find_window(node: &Value, app_id: &str) -> Option<SwayWindow> {
    let text = |key: &str| node.get(key).and_then(Value::as_str);
    if text("app_id") == Some(app_id) {
        let number = |rect: &str, key: &str| {
            node.get(rect)
                .and_then(|rect| rect.get(key))
                .and_then(Value::as_i64)
                .and_then(|value| i32::try_from(value).ok())
        };
        let container = |key| number("rect", key);
        let content = |key| number("window_rect", key);
        return Some(SwayWindow {
            app_id: app_id.to_owned(),
            title: text("name").unwrap_or_default().to_owned(),
            floating: text("type") == Some("floating_con"),
            focused: node.get("focused").and_then(Value::as_bool) == Some(true),
            // the content sits inside the container's border and title bar
            x: container("x")? + content("x")?,
            y: container("y")? + content("y")?,
            width: content("width")?,
            height: content("height")?,
        });
    }
    ["nodes", "floating_nodes"]
        .into_iter()
        .filter_map(|key| node.get(key)?.as_array())
        .flatten()
        .find_map(|child| find_window(child, app_id))
}

/// The first window of class `app_id` in Hyprland's clients; its box is the content's.
fn hyprland_window(app_id: &str) -> Result<Option<SwayWindow>, String> {
    let clients = hyprctl_json(&["clients"])?;
    let active = hyprctl_json(&["activewindow"])?;
    let number = |value: &Value, key: &str, index: usize| {
        value
            .get(key)
            .and_then(|pair| pair.get(index))
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
    };
    Ok(clients
        .as_array()
        .into_iter()
        .flatten()
        .find(|client| client.get("class").and_then(Value::as_str) == Some(app_id))
        .and_then(|client| {
            Some(SwayWindow {
                app_id: app_id.to_owned(),
                title: client.get("title")?.as_str()?.to_owned(),
                floating: client.get("floating")?.as_bool()?,
                focused: client.get("address") == active.get("address"),
                x: number(client, "at", 0)?,
                y: number(client, "at", 1)?,
                width: number(client, "size", 0)?,
                height: number(client, "size", 1)?,
            })
        }))
}

/// The first window of `app_id` in niri's windows. niri 26.04 gives a position only to a floating
/// window, so a tiled window is at 0,0; its size is the window's.
fn niri_window(app_id: &str) -> Result<Option<SwayWindow>, String> {
    let windows = niri_json(&["windows"])?;
    let pair = |value: &Value, index: usize| {
        value.get(index).and_then(Value::as_f64).map(|number| {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "a window's size and place are a few thousand pixels"
            )]
            let rounded = number.round() as i32;
            rounded
        })
    };
    Ok(windows
        .as_array()
        .into_iter()
        .flatten()
        .find(|window| window.get("app_id").and_then(Value::as_str) == Some(app_id))
        .and_then(|window| {
            let layout = window.get("layout")?;
            let tile = layout.get("tile_pos_in_workspace_view");
            let offset = layout.get("window_offset_in_tile");
            let at = |index: usize| {
                let tile = tile.and_then(|tile| pair(tile, index)).unwrap_or(0);
                let offset = offset.and_then(|offset| pair(offset, index)).unwrap_or(0);
                tile + offset
            };
            let size = layout.get("window_size")?;
            Some(SwayWindow {
                app_id: app_id.to_owned(),
                title: window.get("title")?.as_str()?.to_owned(),
                floating: window.get("is_floating")?.as_bool()?,
                focused: window.get("is_focused")?.as_bool()?,
                x: at(0),
                y: at(1),
                width: pair(size, 0)?,
                height: pair(size, 1)?,
            })
        }))
}

/// The window of `app_id` in the session's compositor, if one is mapped.
pub(crate) fn sway_window(app_id: &str) -> Result<Option<SwayWindow>, String> {
    if compositor() == Compositor::Niri {
        return niri_window(app_id);
    }
    if compositor() == Compositor::Hyprland {
        return hyprland_window(app_id);
    }
    let tree = crate::session::sway_json("get_tree")?;
    Ok(find_window(&tree, app_id))
}

/// The focused output's rectangle in logical pixels, as `(x, y, width, height)`.
pub(crate) fn focused_output_rect() -> Result<(i32, i32, i32, i32), String> {
    let outputs = outputs()?;
    let output = outputs
        .iter()
        .find(|output| output.focused)
        .or(outputs.first())
        .ok_or_else(|| "the compositor lists no outputs".to_owned())?;
    let rect = output.rect;
    Ok((rect.x, rect.y, rect.width, rect.height))
}

/// The rectangle of the output `name` in logical pixels, as `(x, y, width, height)`.
pub(crate) fn output_rect_of(name: &str) -> Result<(i32, i32, i32, i32), String> {
    let outputs = outputs()?;
    let output = outputs
        .iter()
        .find(|output| output.name == name)
        .ok_or_else(|| format!("the compositor lists no output {name}"))?;
    let rect = output.rect;
    Ok((rect.x, rect.y, rect.width, rect.height))
}

/// The output a window is on: its own, or the focused one for a window that follows none.
fn output_of<'a>(window: &WindowStats, outputs: &'a [Output]) -> Option<&'a Output> {
    match &window.output {
        Some(name) => outputs.iter().find(|output| &output.name == name),
        None => outputs.iter().find(|output| output.focused),
    }
}

/// Which edge a window reserves space along, and how much (wlroots: one edge, or one edge and both
/// perpendicular ones; the margin on that edge counts).
fn reserved(anchors: Anchors, zone: i32, margins: Margins) -> Option<(Edge, i32)> {
    if zone <= 0 {
        return None;
    }
    let Anchors {
        top,
        bottom,
        left,
        right,
    } = anchors;
    if top && !bottom && left == right {
        Some((Edge::Top, zone.saturating_add(margins.top)))
    } else if bottom && !top && left == right {
        Some((Edge::Bottom, zone.saturating_add(margins.bottom)))
    } else if left && !right && top == bottom {
        Some((Edge::Left, zone.saturating_add(margins.left)))
    } else if right && !left && top == bottom {
        Some((Edge::Right, zone.saturating_add(margins.right)))
    } else {
        None
    }
}

#[derive(Clone, Copy)]
enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

/// Where the window's top left corner is in the output layout, in logical pixels.
///
/// A window that ignores exclusive zones (`-1`) is arranged against the whole output, any other
/// against what the other windows' zones leave. Layer order between windows is not modelled: a
/// wrong guess shows as a pointer that lands off the expected point, which the caller corrects.
pub(crate) fn origin(
    window: &WindowStats,
    all: &[WindowStats],
    outputs: &[Output],
) -> Result<(i32, i32), String> {
    arranged(window, all, outputs).map(|(origin, _)| origin)
}

/// [`origin`] and the area the window was arranged against: the output less the zones of the
/// other windows, whole for a window that ignores them.
fn arranged(
    window: &WindowStats,
    all: &[WindowStats],
    outputs: &[Output],
) -> Result<((i32, i32), Rect), String> {
    if window.placement.is_none() && window.title.is_some() {
        // a normal window: the compositor placed it, so sway's tree says where
        let found = sway_window(&window.namespace)?
            .ok_or_else(|| format!("sway's tree has no window of app id {}", window.namespace))?;
        let area = output_of(window, outputs).map_or(
            Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            |output| output.rect,
        );
        return Ok(((found.x, found.y), area));
    }
    let output =
        output_of(window, outputs).ok_or_else(|| "the window's output is unknown".to_owned())?;
    let placement = window
        .placement
        .ok_or_else(|| "the window has no layer-shell placement".to_owned())?;
    let mut area = output.rect;
    if placement.exclusive_zone != -1 {
        for other in all.iter().filter(|other| other.shown) {
            let (Some(theirs), Some(their_output)) = (other.placement, output_of(other, outputs))
            else {
                continue;
            };
            if their_output.name != output.name
                || (other.namespace == window.namespace && other.output == window.output)
            {
                continue;
            }
            match reserved(theirs.anchors, theirs.exclusive_zone, theirs.margins) {
                Some((Edge::Top, zone)) => {
                    area.y += zone;
                    area.height -= zone;
                }
                Some((Edge::Bottom, zone)) => area.height -= zone,
                Some((Edge::Left, zone)) => {
                    area.x += zone;
                    area.width -= zone;
                }
                Some((Edge::Right, zone)) => area.width -= zone,
                None => {}
            }
        }
    }
    let size = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
    let (width, height) = (size(window.width), size(window.height));
    let Anchors {
        top,
        bottom,
        left,
        right,
    } = placement.anchors;
    let m = placement.margins;
    let x = if left {
        area.x + m.left
    } else if right {
        area.x + area.width - width - m.right
    } else {
        area.x + (area.width - width) / 2
    };
    let y = if top {
        area.y + m.top
    } else if bottom {
        area.y + area.height - height - m.bottom
    } else {
        area.y + (area.height - height) / 2
    };
    Ok(((x, y), area))
}

/// A rectangle of the output layout in logical pixels, as `(x, y, width, height)`.
pub type Bounds = (i32, i32, i32, i32);

/// A shown window of the shell and where the kit places it.
///
/// A layer-shell window's place is the compositor's secret, so `rect` is what the window asked for
/// and the size it reports, arranged as layer shell does; a normal window's is the compositor's.
#[derive(Clone, Debug)]
pub struct Placed {
    /// What the shell says of the window.
    pub stats: WindowStats,
    /// The output it is on.
    pub output: String,
    /// That output's rectangle.
    pub output_rect: Bounds,
    /// The area layer shell arranged it in: the output less the zones other windows reserve.
    pub area: Bounds,
    /// Where it is; `None` for a lock window, which the compositor sizes to its output.
    pub rect: Option<Bounds>,
}

fn bounds(rect: Rect) -> Bounds {
    (rect.x, rect.y, rect.width, rect.height)
}

/// Every shown window of the shell that is mapped, placed.
pub(crate) fn placements(stats: &atria_ipc::Stats) -> Result<Vec<Placed>, String> {
    let outputs = outputs()?;
    stats
        .windows
        .iter()
        .filter(|window| window.shown && window.role != atria_ipc::SurfaceRole::Logic)
        .map(|window| {
            let output = output_of(window, &outputs)
                .ok_or_else(|| format!("{}: its output is unknown", window.namespace))?;
            let locked = window.role == atria_ipc::SurfaceRole::Lock;
            let (rect, area) = if locked {
                (None, output.rect)
            } else {
                let ((x, y), area) = arranged(window, &stats.windows, &outputs)
                    .map_err(|error| format!("{}: {error}", window.namespace))?;
                let size = |value: u32| i32::try_from(value).unwrap_or(i32::MAX);
                (Some((x, y, size(window.width), size(window.height))), area)
            };
            Ok(Placed {
                stats: window.clone(),
                output: output.name.clone(),
                output_rect: bounds(output.rect),
                area: bounds(area),
                rect,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use atria_ipc::Placement;

    use super::*;

    fn output(name: &str, focused: bool, x: i32, width: i32) -> Output {
        Output {
            name: name.to_owned(),
            focused,
            scale: 1.0,
            powered: true,
            rect: Rect {
                x,
                y: 0,
                width,
                height: 600,
            },
        }
    }

    fn anchors(edges: &str) -> Anchors {
        Anchors {
            top: edges.contains('t'),
            bottom: edges.contains('b'),
            left: edges.contains('l'),
            right: edges.contains('r'),
        }
    }

    fn margins(top: i32, right: i32, bottom: i32, left: i32) -> Margins {
        Margins {
            top,
            right,
            bottom,
            left,
        }
    }

    fn window(
        namespace: &str,
        on: Option<&str>,
        size: (u32, u32),
        edges: &str,
        zone: i32,
        margins: Margins,
    ) -> WindowStats {
        WindowStats {
            namespace: namespace.to_owned(),
            output: on.map(str::to_owned),
            shown: true,
            width: size.0,
            height: size.1,
            placement: Some(Placement {
                anchors: anchors(edges),
                margins,
                exclusive_zone: zone,
            }),
            ..WindowStats::default()
        }
    }

    fn plain(namespace: &str, on: Option<&str>, size: (u32, u32), edges: &str) -> WindowStats {
        window(namespace, on, size, edges, 0, Margins::default())
    }

    fn two_outputs() -> Vec<Output> {
        vec![output("A", true, 0, 800), output("B", false, 800, 1000)]
    }

    #[test]
    fn a_zone_reserves_its_edge_plus_the_margin_on_that_edge_only() {
        let zone = margins(3, 5, 7, 11);
        let bar = |edges| reserved(anchors(edges), 20, zone);
        assert!(matches!(bar("tlr"), Some((Edge::Top, 23))));
        assert!(matches!(bar("blr"), Some((Edge::Bottom, 27))));
        assert!(matches!(bar("tbl"), Some((Edge::Left, 31))));
        assert!(matches!(bar("tbr"), Some((Edge::Right, 25))));
        assert!(matches!(bar("t"), Some((Edge::Top, 23))));
        // a corner, a window on opposite edges and one anchored to all four reserve nothing
        assert!(bar("tl").is_none());
        assert!(bar("tb").is_none());
        assert!(bar("tblr").is_none());
        assert!(bar("").is_none());
        // no zone, no space
        assert!(reserved(anchors("tlr"), 0, zone).is_none());
        assert!(reserved(anchors("tlr"), -1, zone).is_none());
    }

    #[test]
    fn a_window_sits_at_its_corner_of_its_own_output_by_its_margins() {
        let outputs = two_outputs();
        let corner = |edges, on: Option<&str>| {
            let window = window("w", on, (100, 40), edges, 0, margins(2, 3, 5, 7));
            origin(&window, std::slice::from_ref(&window), &outputs).unwrap()
        };
        assert_eq!(corner("tl", Some("B")), (807, 2));
        assert_eq!(corner("tr", Some("B")), (800 + 1000 - 100 - 3, 2));
        assert_eq!(corner("bl", Some("A")), (7, 600 - 40 - 5));
        assert_eq!(corner("br", Some("A")), (800 - 100 - 3, 600 - 40 - 5));
        // unanchored axes centre
        assert_eq!(corner("", Some("A")), ((800 - 100) / 2, (600 - 40) / 2));
        // a window that follows no output is on the focused one
        assert_eq!(corner("tl", None), (7, 2));
    }

    #[test]
    fn the_zones_of_other_windows_on_the_same_output_move_the_area_and_other_outputs_dont() {
        let outputs = two_outputs();
        let bar = window("bar", Some("A"), (800, 30), "tlr", 30, margins(0, 0, 0, 0));
        let dock = window("dock", Some("A"), (50, 600), "tbl", 50, margins(0, 0, 0, 0));
        let strip = window(
            "strip",
            Some("A"),
            (40, 600),
            "tbr",
            40,
            margins(0, 0, 0, 0),
        );
        let foot = window("foot", Some("A"), (800, 25), "blr", 25, margins(0, 0, 0, 0));
        let elsewhere = window(
            "elsewhere",
            Some("B"),
            (1000, 99),
            "tlr",
            99,
            Margins::default(),
        );
        let hidden = WindowStats {
            shown: false,
            ..window(
                "hidden",
                Some("A"),
                (800, 77),
                "tlr",
                77,
                Margins::default(),
            )
        };
        let panel = plain("panel", Some("A"), (100, 50), "tl");
        let all = [
            bar.clone(),
            dock,
            strip,
            foot,
            elsewhere,
            hidden,
            panel.clone(),
        ];
        // the left dock (50) and the top bar (30) move the corner; the right strip, the foot, a
        // window of the other output and a hidden one don't
        assert_eq!(origin(&panel, &all, &outputs).unwrap(), (50, 30));
        let bottom_right = plain("br", Some("A"), (100, 50), "br");
        let all = [
            bar,
            bottom_right.clone(),
            all[1].clone(),
            all[2].clone(),
            all[3].clone(),
        ];
        assert_eq!(
            origin(&bottom_right, &all, &outputs).unwrap(),
            (800 - 40 - 100, 600 - 25 - 50)
        );
    }

    #[test]
    fn a_window_that_ignores_zones_and_a_window_among_its_own_instances_see_the_whole_output() {
        let outputs = two_outputs();
        let bar = window("bar", Some("A"), (800, 30), "tlr", 30, Margins::default());
        let overlay = window(
            "overlay",
            Some("A"),
            (100, 50),
            "tl",
            -1,
            Margins::default(),
        );
        let all = [bar.clone(), overlay.clone()];
        assert_eq!(origin(&overlay, &all, &outputs).unwrap(), (0, 0));
        // a bar's own zone does not move it: it is the window the others avoid
        assert_eq!(origin(&bar, &all, &outputs).unwrap(), (0, 0));
        // the bar's twin on the other output is no other window to it
        let twin = window("bar", Some("B"), (1000, 30), "tlr", 30, Margins::default());
        let all = [bar, twin.clone()];
        assert_eq!(origin(&twin, &all, &outputs).unwrap(), (800, 0));
    }

    #[test]
    fn a_zone_counts_with_its_margin_and_a_window_with_no_placement_or_output_is_refused() {
        let outputs = two_outputs();
        let bar = window("bar", Some("A"), (800, 30), "tlr", 30, margins(6, 0, 0, 0));
        let below = plain("below", Some("A"), (100, 50), "tl");
        let all = [bar, below.clone()];
        assert_eq!(origin(&below, &all, &outputs).unwrap(), (0, 36));

        let unplaced = WindowStats {
            placement: None,
            ..plain("lock", Some("A"), (100, 50), "tl")
        };
        assert!(origin(&unplaced, &[], &outputs).is_err());
        let lost = plain("lost", Some("C"), (100, 50), "tl");
        assert!(origin(&lost, &[], &outputs).is_err());
    }

    #[test]
    fn a_window_of_the_compositor_is_found_by_app_id_with_its_content_rectangle() {
        let tree = serde_json::json!({
            "type": "root",
            "nodes": [{
                "type": "output",
                "nodes": [{
                    "type": "workspace",
                    "nodes": [{
                        "type": "con", "app_id": "tiled", "name": "Tiled", "focused": false,
                        "rect": { "x": 0, "y": 25, "width": 1920, "height": 1055 },
                        "window_rect": { "x": 2, "y": 0, "width": 1916, "height": 1053 }
                    }],
                    "floating_nodes": [{
                        "type": "floating_con", "app_id": "dialog", "name": "Confirm", "focused": true,
                        "rect": { "x": 773, "y": 449, "width": 374, "height": 181 },
                        "window_rect": { "x": 0, "y": 0, "width": 374, "height": 181 }
                    }]
                }]
            }]
        });
        assert_eq!(
            find_window(&tree, "dialog"),
            Some(SwayWindow {
                app_id: "dialog".into(),
                title: "Confirm".into(),
                floating: true,
                focused: true,
                x: 773,
                y: 449,
                width: 374,
                height: 181
            })
        );
        let tiled = find_window(&tree, "tiled").unwrap();
        assert!(!tiled.floating && !tiled.focused);
        assert_eq!((tiled.x, tiled.y), (2, 25), "inside the border");
        assert_eq!(find_window(&tree, "absent"), None);
    }

    #[test]
    fn a_scaled_output_is_laid_out_in_its_logical_pixels() {
        // 1920x1080 physical at scale 2 next to a 800 wide output: the second starts at 960
        let scaled = Output {
            scale: 2.0,
            rect: Rect {
                x: 0,
                y: 0,
                width: 960,
                height: 540,
            },
            ..output("S", true, 0, 960)
        };
        let outputs = vec![scaled, output("B", false, 960, 800)];
        let bar = window("bar", Some("S"), (960, 15), "tlr", 15, Margins::default());
        let corner = plain("corner", Some("S"), (100, 50), "br");
        let all = [bar, corner.clone()];
        assert_eq!(
            origin(&corner, &all, &outputs).unwrap(),
            (960 - 100, 540 - 50)
        );
        let beside = plain("beside", Some("B"), (100, 50), "tl");
        assert_eq!(
            origin(&beside, std::slice::from_ref(&beside), &outputs).unwrap(),
            (960, 0)
        );
    }
}
