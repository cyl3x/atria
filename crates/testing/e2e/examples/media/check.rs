//! Where things are before a capture: every shown window of the shell inside its output, edge
//! windows on their edges, popups inside the output, and what a capture names unclipped.
//!
//! A layer-shell window's place is the compositor's secret and sway lists no layer surface, so the
//! place is the kit's estimate (what the window asked for, arranged as layer shell does, at the
//! size it reports). The checks that bite are those of size and of the output's bounds; a window
//! that sits where it asked is never caught by its own request.

use atria_e2e::{Bounds, Placed, Shell};
use atria_ipc::{Element, Instances};

use crate::flow::{Crop, Margin, Target};

fn inside(outer: Bounds, inner: Bounds) -> bool {
    inner.0 >= outer.0
        && inner.1 >= outer.1
        && inner.0 + inner.2 <= outer.0 + outer.2
        && inner.1 + inner.3 <= outer.1 + outer.3
}

fn text(bounds: Bounds) -> String {
    format!("{}x{} at {},{}", bounds.2, bounds.3, bounds.0, bounds.1)
}

/// What is wrong with one window's place, if anything.
fn window(placed: &Placed) -> Result<(), String> {
    let name = format!("{} on {}", placed.stats.namespace, placed.output);
    let Some(rect) = placed.rect else {
        // a lock window: the compositor sizes it to its output
        let output = placed.output_rect;
        return if (
            i64::from(placed.stats.width),
            i64::from(placed.stats.height),
        ) == (i64::from(output.2), i64::from(output.3))
        {
            Ok(())
        } else {
            Err(format!(
                "{name} is {}x{}, its output {}",
                placed.stats.width,
                placed.stats.height,
                text(output)
            ))
        };
    };
    if !inside(placed.output_rect, rect) {
        return Err(format!(
            "{name} at {} lies outside its output {}",
            text(rect),
            text(placed.output_rect)
        ));
    }
    let Some(asked) = placed.stats.placement else {
        return Ok(());
    };
    let (anchors, margins, area) = (asked.anchors, asked.margins, placed.area);
    // the edges it is anchored to: its rectangle touches the arranged area's edge, a margin in
    let mut wrong = Vec::new();
    if anchors.left && rect.0 != area.0 + margins.left {
        wrong.push("left edge");
    }
    if anchors.right && rect.0 + rect.2 != area.0 + area.2 - margins.right {
        wrong.push("right edge");
    }
    if anchors.top && rect.1 != area.1 + margins.top {
        wrong.push("top edge");
    }
    if anchors.bottom && rect.1 + rect.3 != area.1 + area.3 - margins.bottom {
        wrong.push("bottom edge");
    }
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{name} at {} does not touch its {} (area {}, margins {margins:?})",
            text(rect),
            wrong.join(" and "),
            text(area)
        ))
    }
}

/// Where a window's top left corner is: a lock window covers its output.
fn origin(placed: &Placed) -> (i32, i32) {
    let at = placed.rect.unwrap_or(placed.output_rect);
    (at.0, at.1)
}

/// The window as the shell lists it: on its output when it is one of several.
fn on(shell: &Shell, placed: &Placed) -> atria_e2e::Window {
    let window = shell.window(&placed.stats.namespace);
    match (&placed.stats.output, placed.stats.instances) {
        (Some(output), Instances::PerOutput) => window.on_output(output),
        _ => window,
    }
}

/// The absolute rectangle of an element: its window's origin and its place in the window; a popup
/// element's coordinates carry the popup's own origin already.
fn absolute(origin: (i32, i32), element: &Element) -> Bounds {
    #[expect(clippy::cast_possible_truncation, reason = "a point on a screen")]
    let at = |value: f64| value.round() as i32;
    (
        origin.0 + at(element.x),
        origin.1 + at(element.y),
        at(element.width),
        at(element.height),
    )
}

fn union(list: &[Bounds]) -> Option<Bounds> {
    let first = *list.first()?;
    Some(list.iter().fold(first, |all, one| {
        let (left, top) = (all.0.min(one.0), all.1.min(one.1));
        let right = (all.0 + all.2).max(one.0 + one.2);
        let bottom = (all.1 + all.3).max(one.1 + one.3);
        (left, top, right - left, bottom - top)
    }))
}

/// Fails with the offending window and rectangle when a shown window is misplaced or a popup
/// leaves its output.
pub(crate) fn placement(shell: &Shell) -> Result<(), String> {
    let all = shell.placements()?;
    for placed in &all {
        window(placed)?;
        let Some(rect) = placed.rect else { continue };
        let elements = on(shell, placed).elements()?;
        let popups: Vec<Bounds> = elements
            .iter()
            .filter(|element| element.popup && element.width > 0.0 && element.height > 0.0)
            .map(|element| absolute((rect.0, rect.1), element))
            .collect();
        if let Some(popup) = union(&popups)
            && !inside(placed.output_rect, popup)
        {
            return Err(format!(
                "a popup of {} on {} at {} lies outside its output {}",
                placed.stats.namespace,
                placed.output,
                text(popup),
                text(placed.output_rect)
            ));
        }
    }
    Ok(())
}

/// The rectangle a capture shows, margin included and clamped to the output the crop is on.
///
/// # Errors
///
/// When a window the crop names is not shown, its elements can't be listed or none of them shows,
/// an element it names is clipped by its window, the compositor's place for the window is unknown,
/// or the crop lies outside the output. An element that is missing or ambiguous fails the test
/// instead.
pub(crate) fn crop(
    shell: &Shell,
    crop: &Crop,
    margin: Margin,
    screen: Bounds,
) -> Result<Bounds, String> {
    let all = shell.placements()?;
    let place = |namespace: &str| {
        all.iter()
            .find(|placed| placed.stats.namespace == namespace)
            .ok_or_else(|| format!("{namespace} is not shown"))
    };
    let named = match crop {
        Crop::Full => screen,
        Crop::Window(namespace) => {
            let placed = place(namespace)?;
            placed.rect.unwrap_or(placed.output_rect)
        }
        Crop::Element(namespace, id) => {
            let placed = place(namespace)?;
            let origin = origin(placed);
            let window = on(shell, placed);
            let found = match id {
                Target::Id(id) => window.id(id),
                Target::Label(label) => window.label(label),
                Target::Role(role) => window.role(role),
                Target::LabelRole(label, role) => window.label(label).with_role(role),
            }
            .element();
            if !found.popup {
                clipped(namespace, placed, &found)?;
            }
            absolute(origin, &found)
        }
        Crop::Elements(namespace) => {
            let placed = place(namespace)?;
            let origin = origin(placed);
            let list: Vec<Bounds> = on(shell, placed)
                .elements()?
                .iter()
                .filter(|element| {
                    element.opacity > 0.0 && element.width > 0.0 && element.height > 0.0
                })
                .map(|element| {
                    if !element.popup {
                        clipped(namespace, placed, element)?;
                    }
                    Ok(absolute(origin, element))
                })
                .collect::<Result<_, String>>()?;
            union(&list).ok_or_else(|| format!("{namespace} has no element to show"))?
        }
    };
    let (top, right, bottom, left) = margin.sides();
    let wide = (
        named.0 - left,
        named.1 - top,
        named.2 + left + right,
        named.3 + top + bottom,
    );
    let (x0, y0) = (wide.0.max(screen.0), wide.1.max(screen.1));
    let (x1, y1) = (
        (wide.0 + wide.2).min(screen.0 + screen.2),
        (wide.1 + wide.3).min(screen.1 + screen.3),
    );
    if x1 <= x0 || y1 <= y0 {
        return Err(format!(
            "the crop {} is outside the output {}",
            text(wide),
            text(screen)
        ));
    }
    Ok((x0, y0, x1 - x0, y1 - y0))
}

/// An element a capture names must lie inside its window, or the window cuts it.
fn clipped(namespace: &str, placed: &Placed, element: &Element) -> Result<(), String> {
    let (width, height) = (
        f64::from(placed.stats.width),
        f64::from(placed.stats.height),
    );
    if element.x < 0.0
        || element.y < 0.0
        || element.x + element.width > width
        || element.y + element.height > height
    {
        return Err(format!(
            "{} {:?} at {},{} {}x{} is clipped by {namespace} ({}x{})",
            element.role,
            element.label,
            element.x,
            element.y,
            element.width,
            element.height,
            placed.stats.width,
            placed.stats.height
        ));
    }
    Ok(())
}
