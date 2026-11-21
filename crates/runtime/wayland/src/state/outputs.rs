use super::State;
use crate::{
    platform::Output,
    power::{self, Entry, Power, PowerData},
};
use smithay_client_toolkit::output::{OutputHandler, OutputInfo, OutputState};
use wayland_client::{
    Connection, QueueHandle,
    protocol::wl_output::{Transform, WlOutput},
};

impl OutputHandler for State {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {
        self.refresh_outputs(None);
    }

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {
        self.refresh_outputs(None);
    }

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.refresh_outputs(Some(&output));
    }
}

/// The platform's view of an output; `None` while the compositor hasn't named it.
fn output_of(info: &OutputInfo) -> Option<Output> {
    let name = info.name.clone()?;
    let mode = info
        .modes
        .iter()
        .find(|mode| mode.current)
        .map(|mode| mode.dimensions);
    Some(output_geometry(
        name,
        &Reported {
            mode,
            transform: info.transform,
            scale_factor: info.scale_factor,
            logical_size: info.logical_size,
            position: info.logical_position.unwrap_or(info.location),
        },
    ))
}

/// What the compositor said about an output's geometry.
struct Reported {
    mode: Option<(i32, i32)>,
    transform: Transform,
    scale_factor: i32,
    logical_size: Option<(i32, i32)>,
    position: (i32, i32),
}

fn output_geometry(name: String, reported: &Reported) -> Output {
    // the mode is the panel's; the logical size is after the output's transform
    let mode = reported
        .mode
        .map(|(width, height)| match reported.transform {
            Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270 => {
                (height, width)
            }
            _ => (width, height),
        });
    let integer_scale = reported.scale_factor.max(1);
    let (width, height) = reported.logical_size.unwrap_or_else(|| {
        mode.map_or((0, 0), |(width, height)| {
            (width / integer_scale, height / integer_scale)
        })
    });
    let scale = match (reported.logical_size, mode) {
        (Some((logical, _)), Some((physical, _))) if logical > 0 => {
            // fractional scales are multiples of 1/120, as wp_fractional_scale_v1 counts them
            (f64::from(physical) / f64::from(logical) * 120.0).round() / 120.0
        }
        _ => f64::from(integer_scale),
    };
    Output {
        name,
        scale,
        x: reported.position.0,
        y: reported.position.1,
        width,
        height,
    }
}

impl State {
    /// Tells every window the output it is on now, if that changed.
    pub(super) fn tell_outputs(&self) {
        for surface in &self.surfaces {
            let Some(window) = surface.window.upgrade() else {
                continue;
            };
            let output = surface
                .entered
                .iter()
                .rev()
                .find_map(|entered| output_of(&self.outputs.info(entered)?));
            window.output_changed(output);
        }
    }

    /// Publishes the named outputs, without `gone`, which is on its way out.
    fn refresh_outputs(&mut self, gone: Option<&WlOutput>) {
        let outputs: Vec<Output> = self
            .outputs
            .outputs()
            .filter(|output| Some(output) != gone)
            .filter_map(|output| output_of(&self.outputs.info(&output)?))
            .collect();
        let mut known = self.shared.outputs.borrow_mut();
        if *known != outputs {
            tracing::debug!(?outputs, "outputs changed");
            *known = outputs;
            self.shared.outputs_changed.set(true);
        }
        drop(known);
        self.tell_outputs();
        self.attach_lock_surfaces();
        self.sync_output_powers(gone);
    }

    /// Gives every output a power object and drops those of outputs that are gone (`gone` is on
    /// its way out), then publishes the powered-off set.
    fn sync_output_powers(&mut self, gone: Option<&WlOutput>) {
        let Some(manager) = &self.power_manager else {
            return;
        };
        let present: Vec<WlOutput> = self
            .outputs
            .outputs()
            .filter(|output| Some(output) != gone)
            .collect();
        self.output_powers.retain(|entry| {
            let keep = present.contains(&entry.output);
            if !keep && let Some(object) = &entry.object {
                object.destroy();
            }
            keep
        });
        for output in present {
            if self
                .output_powers
                .iter()
                .all(|entry| entry.output != output)
            {
                let object = manager.get_output_power(&output, &self.qh, PowerData(output.clone()));
                self.output_powers.push(Entry {
                    output,
                    object: Some(object),
                    power: Power::Unknown,
                });
            }
        }
        self.publish_powered_off();
    }

    /// Records an output's power: `failed` drops its object, and the output counts as on.
    pub(crate) fn set_output_power(&mut self, output: &WlOutput, power: Power, failed: bool) {
        let Some(entry) = self
            .output_powers
            .iter_mut()
            .find(|entry| &entry.output == output)
        else {
            return;
        };
        entry.power = power;
        if failed && let Some(object) = entry.object.take() {
            tracing::debug!("the compositor refused an output's power object");
            object.destroy();
        }
        self.publish_powered_off();
    }

    fn publish_powered_off(&self) {
        let outputs: Vec<(Option<String>, Power)> = self
            .output_powers
            .iter()
            .map(|entry| {
                let name = self.outputs.info(&entry.output).and_then(|info| info.name);
                (name, entry.power)
            })
            .collect();
        let names = power::powered_off(
            outputs
                .iter()
                .map(|(name, power)| (name.as_deref(), *power)),
        );
        let mut known = self.shared.powered_off.borrow_mut();
        if *known != names {
            tracing::debug!(?names, "powered-off outputs changed");
            *known = names;
            self.shared.powered_off_changed.set(true);
        }
    }

    pub(super) fn output_named(&self, name: &str) -> Option<WlOutput> {
        self.outputs.outputs().find(|output| {
            self.outputs
                .info(output)
                .is_some_and(|info| info.name.as_deref() == Some(name))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reported(scale_factor: i32, transform: Transform, logical: Option<(i32, i32)>) -> Reported {
        Reported {
            mode: Some((2560, 1440)),
            transform,
            scale_factor,
            logical_size: logical,
            position: (1280, -40),
        }
    }

    fn geometry(reported: &Reported) -> Output {
        output_geometry("DP-1".into(), reported)
    }

    #[test]
    fn a_fractional_scale_is_the_mode_over_the_logical_size() {
        let output = geometry(&reported(2, Transform::Normal, Some((1707, 960))));

        assert!((output.scale - 1.5).abs() < 0.01, "{}", output.scale);
        assert_eq!((output.x, output.y), (1280, -40));
        assert_eq!((output.width, output.height), (1707, 960));
    }

    #[test]
    fn a_rotated_output_swaps_the_mode() {
        let output = geometry(&reported(1, Transform::_90, Some((1440, 2560))));

        assert!((output.scale - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn without_a_logical_size_the_integer_scale_stands_in() {
        let output = geometry(&reported(2, Transform::Normal, None));

        assert!((output.scale - 2.0).abs() < f64::EPSILON);
        assert_eq!((output.width, output.height), (1280, 720));
    }

    #[test]
    fn without_a_mode_the_size_is_unknown() {
        let output = geometry(&Reported {
            mode: None,
            ..reported(1, Transform::Normal, None)
        });

        assert_eq!((output.width, output.height), (0, 0));
    }
}
