//! The outputs `wlr-output-management` announces, the changes staged for them, and the
//! transaction that applies them with a way back. Plain data keyed by the protocol objects' ids,
//! so it is tested without a compositor.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tracing::warn;

use atria_core::actor::Failure;

use crate::command::Ended;
use crate::state::{
    Head, Mode, ModeId, OutputFailureReason, OutputId, OutputStatus, OutputsState, Transform,
};

/// How often a rollback is tried when the outputs changed under it.
const ROLLBACK_ATTEMPTS: u8 = 3;

/// One property of an output to change, absolutely.
#[derive(Debug, Clone, PartialEq)]
pub enum OutputChange {
    /// Turns the output on or off.
    Enabled(bool),
    /// Switches to one of the output's modes.
    Mode(ModeId),
    /// Sets the scale, which must be above 0.
    Scale(f64),
    /// Rotates or flips the output.
    Transform(Transform),
    /// Moves the output's top-left corner in the compositor's logical space.
    Position {
        /// The left edge.
        x: i32,
        /// The top edge.
        y: i32,
    },
    /// Turns adaptive sync on or off.
    AdaptiveSync(bool),
}

#[derive(Debug, Default, Clone)]
struct Pending {
    enabled: Option<bool>,
    mode: Option<ModeId>,
    scale: Option<f64>,
    transform: Option<Transform>,
    position: Option<(i32, i32)>,
    adaptive_sync: Option<bool>,
}

/// The changes staged and not yet applied, by output.
#[derive(Debug, Default, Clone)]
pub(crate) struct Staged(HashMap<OutputId, Pending>);

impl Staged {
    /// Stages `change` for `output`; a later change of the same property wins.
    pub(crate) fn stage(&mut self, output: OutputId, change: OutputChange) {
        let pending = self.0.entry(output).or_default();
        match change {
            OutputChange::Enabled(enabled) => pending.enabled = Some(enabled),
            OutputChange::Mode(mode) => pending.mode = Some(mode),
            OutputChange::Scale(scale) => pending.scale = Some(scale),
            OutputChange::Transform(transform) => pending.transform = Some(transform),
            OutputChange::Position { x, y } => pending.position = Some((x, y)),
            OutputChange::AdaptiveSync(on) => pending.adaptive_sync = Some(on),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}

/// What one output is to be after a configuration.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Target<K> {
    Disabled,
    Enabled {
        mode: Option<K>,
        position: (i32, i32),
        transform: Transform,
        scale: f64,
        adaptive_sync: Option<bool>,
    },
}

/// A complete configuration: every output present, each enabled with its properties or disabled.
/// The protocol demands all of them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Plan<K> {
    pub(crate) heads: Vec<(K, Target<K>)>,
}

#[derive(Debug)]
struct ModeEntry<K> {
    key: K,
    width: i32,
    height: i32,
    refresh: i32,
    preferred: bool,
}

impl<K> ModeEntry<K> {
    fn id(&self) -> ModeId {
        ModeId(format!("{}x{}@{}", self.width, self.height, self.refresh))
    }
}

#[derive(Debug)]
struct HeadEntry<K> {
    key: K,
    name: String,
    description: String,
    make: String,
    model: String,
    serial: String,
    modes: Vec<ModeEntry<K>>,
    enabled: bool,
    current: Option<K>,
    position: (i32, i32),
    transform: Transform,
    scale: f64,
    adaptive_sync: Option<bool>,
}

#[derive(Debug)]
pub(crate) struct Book<K> {
    heads: Vec<HeadEntry<K>>,
}

impl<K> Default for Book<K> {
    fn default() -> Self {
        Self { heads: Vec::new() }
    }
}

/// `wl_output.transform`'s values.
pub(crate) fn transform_from_wire(raw: u32) -> Transform {
    match raw {
        1 => Transform::Rotated90,
        2 => Transform::Rotated180,
        3 => Transform::Rotated270,
        4 => Transform::Flipped,
        5 => Transform::Flipped90,
        6 => Transform::Flipped180,
        7 => Transform::Flipped270,
        _ => Transform::Normal,
    }
}

pub(crate) fn transform_to_wire(transform: Transform) -> u32 {
    match transform {
        Transform::Normal => 0,
        Transform::Rotated90 => 1,
        Transform::Rotated180 => 2,
        Transform::Rotated270 => 3,
        Transform::Flipped => 4,
        Transform::Flipped90 => 5,
        Transform::Flipped180 => 6,
        Transform::Flipped270 => 7,
    }
}

impl<K: Clone + PartialEq> Book<K> {
    pub(crate) fn head_added(&mut self, key: K) {
        self.heads.push(HeadEntry {
            key,
            name: String::new(),
            description: String::new(),
            make: String::new(),
            model: String::new(),
            serial: String::new(),
            modes: Vec::new(),
            enabled: false,
            current: None,
            position: (0, 0),
            transform: Transform::Normal,
            scale: 1.0,
            adaptive_sync: None,
        });
    }

    fn head_mut(&mut self, key: &K) -> Option<&mut HeadEntry<K>> {
        self.heads.iter_mut().find(|head| head.key == *key)
    }

    pub(crate) fn name(&mut self, key: &K, name: String) {
        if let Some(head) = self.head_mut(key) {
            head.name = name;
        }
    }

    pub(crate) fn description(&mut self, key: &K, text: String) {
        if let Some(head) = self.head_mut(key) {
            head.description = text;
        }
    }

    pub(crate) fn make(&mut self, key: &K, text: String) {
        if let Some(head) = self.head_mut(key) {
            head.make = text;
        }
    }

    pub(crate) fn model(&mut self, key: &K, text: String) {
        if let Some(head) = self.head_mut(key) {
            head.model = text;
        }
    }

    pub(crate) fn serial(&mut self, key: &K, text: String) {
        if let Some(head) = self.head_mut(key) {
            head.serial = text;
        }
    }

    pub(crate) fn enabled(&mut self, key: &K, enabled: bool) {
        if let Some(head) = self.head_mut(key) {
            head.enabled = enabled;
            if !enabled {
                head.current = None;
            }
        }
    }

    pub(crate) fn current_mode(&mut self, key: &K, mode: K) {
        if let Some(head) = self.head_mut(key) {
            head.current = Some(mode);
        }
    }

    pub(crate) fn position(&mut self, key: &K, x: i32, y: i32) {
        if let Some(head) = self.head_mut(key) {
            head.position = (x, y);
        }
    }

    pub(crate) fn transform(&mut self, key: &K, raw: u32) {
        if let Some(head) = self.head_mut(key) {
            head.transform = transform_from_wire(raw);
        }
    }

    pub(crate) fn scale(&mut self, key: &K, scale: f64) {
        if let Some(head) = self.head_mut(key) {
            head.scale = scale;
        }
    }

    pub(crate) fn adaptive_sync(&mut self, key: &K, on: bool) {
        if let Some(head) = self.head_mut(key) {
            head.adaptive_sync = Some(on);
        }
    }

    pub(crate) fn head_finished(&mut self, key: &K) {
        self.heads.retain(|head| head.key != *key);
    }

    pub(crate) fn mode_added(&mut self, head: &K, key: K) {
        if let Some(head) = self.head_mut(head) {
            head.modes.push(ModeEntry {
                key,
                width: 0,
                height: 0,
                refresh: 0,
                preferred: false,
            });
        }
    }

    fn mode_mut(&mut self, key: &K) -> Option<&mut ModeEntry<K>> {
        self.heads
            .iter_mut()
            .flat_map(|head| head.modes.iter_mut())
            .find(|mode| mode.key == *key)
    }

    pub(crate) fn mode_size(&mut self, key: &K, width: i32, height: i32) {
        if let Some(mode) = self.mode_mut(key) {
            mode.width = width;
            mode.height = height;
        }
    }

    pub(crate) fn mode_refresh(&mut self, key: &K, refresh: i32) {
        if let Some(mode) = self.mode_mut(key) {
            mode.refresh = refresh;
        }
    }

    pub(crate) fn mode_preferred(&mut self, key: &K) {
        if let Some(mode) = self.mode_mut(key) {
            mode.preferred = true;
        }
    }

    pub(crate) fn mode_finished(&mut self, key: &K) {
        for head in &mut self.heads {
            head.modes.retain(|mode| mode.key != *key);
            if head.current.as_ref() == Some(key) {
                head.current = None;
            }
        }
    }

    /// The key of the head named `id`.
    pub(crate) fn head_key(&self, id: &OutputId) -> Option<K> {
        self.heads
            .iter()
            .find(|head| head.name == id.0)
            .map(|head| head.key.clone())
    }

    fn current_size(head: &HeadEntry<K>) -> Option<(i32, i32)> {
        let mode = head
            .modes
            .iter()
            .find(|mode| Some(&mode.key) == head.current.as_ref())?;
        Some(if head.transform.swaps_axes() {
            (mode.height, mode.width)
        } else {
            (mode.width, mode.height)
        })
    }

    /// How the enabled head named `name` shows its pixels; `None` while it is off or has no mode.
    pub(crate) fn geometry_of(&self, name: &str) -> Option<crate::sample::Geometry> {
        let head = self
            .heads
            .iter()
            .find(|head| head.name == name && head.enabled)?;
        let (width, height) = Self::current_size(head)?;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the compositor holds the scale as an f32"
        )]
        let scale = head.scale as f32;
        Some(crate::sample::Geometry {
            width: u32::try_from(width).ok()?,
            height: u32::try_from(height).ok()?,
            scale,
            transform: head.transform,
        })
    }

    /// The scale of the head named `name`.
    pub(crate) fn scale_of(&self, name: &str) -> Option<f64> {
        self.heads
            .iter()
            .find(|head| head.name == name)
            .map(|head| head.scale)
    }

    /// The published heads. `logical` is `xdg-output`'s logical size by output name, with the scale
    /// it was sent for; where an output has none, or the head's scale has moved on since, it is the
    /// mode's over the scale, so a head never shows a scale with another scale's size.
    pub(crate) fn snapshot(&self, logical: &HashMap<String, ((i32, i32), f64)>) -> Vec<Head> {
        self.heads
            .iter()
            .filter(|head| !head.name.is_empty())
            .map(|head| {
                let (width, height) = if head.enabled {
                    logical
                        .get(&head.name)
                        .filter(|(_, scale)| (scale - head.scale).abs() < 1e-6)
                        .map_or_else(|| {
                        Self::current_size(head).map_or((0, 0), |(width, height)| {
                            let scale = head.scale.max(f64::EPSILON);
                            #[expect(
                                clippy::cast_possible_truncation,
                                reason = "a mode's size over a positive scale fits an i32 for any real output"
                            )]
                            let size = (
                                (f64::from(width) / scale).round() as i32,
                                (f64::from(height) / scale).round() as i32,
                            );
                            size
                        })
                    }, |(size, _)| *size)
                } else {
                    (0, 0)
                };
                Head {
                    id: OutputId(head.name.clone()),
                    description: head.description.clone(),
                    make: head.make.clone(),
                    model: head.model.clone(),
                    serial: head.serial.clone(),
                    enabled: head.enabled,
                    modes: head
                        .modes
                        .iter()
                        .map(|mode| Mode {
                            id: mode.id(),
                            width: u32::try_from(mode.width).unwrap_or(0),
                            height: u32::try_from(mode.height).unwrap_or(0),
                            refresh_mhz: u32::try_from(mode.refresh).unwrap_or(0),
                            preferred: mode.preferred,
                        })
                        .collect(),
                    current_mode: head
                        .current
                        .as_ref()
                        .and_then(|key| head.modes.iter().find(|mode| mode.key == *key))
                        .map(ModeEntry::id),
                    x: if head.enabled { head.position.0 } else { 0 },
                    y: if head.enabled { head.position.1 } else { 0 },
                    width: u32::try_from(width).unwrap_or(0),
                    height: u32::try_from(height).unwrap_or(0),
                    scale: head.scale,
                    transform: head.transform,
                    adaptive_sync: head.adaptive_sync,
                }
            })
            .collect()
    }

    /// The outputs as they are now, as a configuration that changes nothing.
    pub(crate) fn current_plan(&self) -> Plan<K> {
        Plan {
            heads: self
                .heads
                .iter()
                .map(|head| (head.key.clone(), Self::current_target(head)))
                .collect(),
        }
    }

    fn current_target(head: &HeadEntry<K>) -> Target<K> {
        if head.enabled {
            Target::Enabled {
                mode: head.current.clone(),
                position: head.position,
                transform: head.transform,
                scale: head.scale,
                adaptive_sync: head.adaptive_sync,
            }
        } else {
            Target::Disabled
        }
    }

    /// The configuration that results from `staged` on the outputs as they are.
    ///
    /// # Errors
    ///
    /// Says why the changes can't be a configuration: an unknown output or mode, a scale that is
    /// not above 0, or no output left on.
    pub(crate) fn plan(&self, staged: &Staged) -> Result<Plan<K>, String> {
        if staged.is_empty() {
            return Err("no changes are staged".into());
        }
        for name in staged.0.keys() {
            if self.head_key(name).is_none() {
                return Err(format!("no output {}", name.0));
            }
        }
        let mut heads = Vec::with_capacity(self.heads.len());
        for head in &self.heads {
            let pending = staged.0.get(&OutputId(head.name.clone()));
            let Some(pending) = pending else {
                heads.push((head.key.clone(), Self::current_target(head)));
                continue;
            };
            // staging another property of an output that is off leaves it off
            if !pending.enabled.unwrap_or(head.enabled) {
                heads.push((head.key.clone(), Target::Disabled));
                continue;
            }
            let mode = match &pending.mode {
                Some(id) => Some(
                    head.modes
                        .iter()
                        .find(|mode| mode.id() == *id)
                        .map(|mode| mode.key.clone())
                        .ok_or_else(|| format!("{} has no mode {}", head.name, id.0))?,
                ),
                None => head.current.clone(),
            };
            let scale = pending.scale.unwrap_or(head.scale);
            if scale.is_nan() || scale <= 0.0 {
                return Err(format!("{}: the scale must be above 0", head.name));
            }
            heads.push((
                head.key.clone(),
                Target::Enabled {
                    mode,
                    position: pending.position.unwrap_or(head.position),
                    transform: pending.transform.unwrap_or(head.transform),
                    scale,
                    adaptive_sync: pending.adaptive_sync.or(head.adaptive_sync),
                },
            ));
        }
        if heads
            .iter()
            .all(|(_, target)| matches!(target, Target::Disabled))
        {
            return Err("at least one output must stay on".into());
        }
        Ok(Plan { heads })
    }

    /// `previous` made current again: every output now present goes back to what `previous` says,
    /// and one it doesn't know stays as it is.
    pub(crate) fn restoring(&self, previous: &Plan<K>) -> Plan<K> {
        Plan {
            heads: self
                .heads
                .iter()
                .map(|head| {
                    let target = previous
                        .heads
                        .iter()
                        .find(|(key, _)| *key == head.key)
                        .map_or_else(|| Self::current_target(head), |(_, target)| target.clone());
                    (head.key.clone(), target)
                })
                .collect(),
        }
    }
}

/// What the compositor said about a configuration it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Succeeded,
    Failed,
    Cancelled,
}

/// What the connection is to send next for a transaction.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Step<K> {
    /// Test this configuration.
    Test(Plan<K>),
    /// Apply this configuration.
    Apply(Plan<K>),
    /// Apply the outputs as they were before, on the outputs present now.
    Restore(Plan<K>),
}

#[derive(Debug)]
enum Phase<K> {
    Idle,
    /// A test of the staged changes is out; nothing else follows.
    Testing,
    /// The test before an apply is out.
    CheckingBeforeApply {
        plan: Plan<K>,
        previous: Plan<K>,
        confirm: Duration,
    },
    /// The apply is out.
    Applying {
        previous: Plan<K>,
        confirm: Duration,
    },
    /// In effect, waiting for the confirmation.
    Confirming {
        previous: Plan<K>,
        deadline: Instant,
    },
    /// The way back is out.
    RollingBack {
        previous: Plan<K>,
        attempts: u8,
    },
}

/// The transaction of changing outputs: test, apply, wait for a confirmation, or restore.
#[derive(Debug)]
pub(crate) struct Transaction<K> {
    phase: Phase<K>,
    status: OutputStatus,
    /// When the confirmation runs out, in seconds since the Unix epoch; fixed when it begins.
    confirm_end: f64,
    /// The tests and applies that ended since the connection last took them.
    ended: Vec<Ended>,
}

impl<K> Default for Transaction<K> {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            status: OutputStatus::Idle,
            confirm_end: 0.0,
            ended: Vec::new(),
        }
    }
}

impl<K: Clone + PartialEq> Transaction<K> {
    /// Whether something is out or waited for: the outputs must stay bound.
    pub(crate) fn busy(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    /// The tests and applies that ended and weren't taken yet.
    pub(crate) fn peek_ended(&self) -> &[Ended] {
        &self.ended
    }

    /// The tests and applies that ended since the last call.
    pub(crate) fn take_ended(&mut self) -> Vec<Ended> {
        std::mem::take(&mut self.ended)
    }

    /// When the confirmation runs out.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::Confirming { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    /// Writes status and the confirmation's end into `state`. `wall` is the wall clock's seconds
    /// since the epoch at `now`: the end moves with it when the clocks went apart by more than a
    /// second since (a suspend stops the monotonic one).
    pub(crate) fn fill(&mut self, state: &mut OutputsState, now: Instant, wall: f64) {
        state.status = self.status;
        if let Phase::Confirming { deadline, .. } = &self.phase {
            let current = wall + deadline.saturating_duration_since(now).as_secs_f64();
            if (self.confirm_end - current).abs() > 1.0 {
                self.confirm_end = current;
            }
            state.confirm_end = self.confirm_end;
        } else {
            state.confirm_end = 0.0;
        }
    }

    /// The test out ended.
    fn tested(&mut self, outcome: Result<(), Failure<OutputFailureReason>>) {
        self.ended.push(Ended::Test(outcome));
    }

    /// The apply, its test included, ended.
    fn applied(&mut self, outcome: Result<(), Failure<OutputFailureReason>>) {
        self.ended.push(Ended::Apply(outcome));
    }

    /// Starts a test of `plan`. `None` when it can't start: the test's attempt says why.
    pub(crate) fn test(&mut self, plan: Result<Plan<K>, String>) -> Option<Step<K>> {
        if self.busy() {
            self.tested(Err(Failure::new(OutputFailureReason::NotAllowed, BUSY)));
            return None;
        }
        match plan {
            Ok(plan) => {
                self.phase = Phase::Testing;
                Some(Step::Test(plan))
            }
            Err(reason) => {
                self.tested(Err(Failure::new(OutputFailureReason::Invalid, reason)));
                None
            }
        }
    }

    /// Starts applying `plan`, after a test; `previous` is what to restore, and `confirm` how
    /// long the new outputs have to be confirmed (zero: not at all).
    pub(crate) fn apply(
        &mut self,
        plan: Result<Plan<K>, String>,
        previous: Plan<K>,
        confirm: Duration,
    ) -> Option<Step<K>> {
        if self.busy() {
            self.applied(Err(Failure::new(OutputFailureReason::NotAllowed, BUSY)));
            return None;
        }
        match plan {
            Ok(plan) => {
                self.phase = Phase::CheckingBeforeApply {
                    plan: plan.clone(),
                    previous,
                    confirm,
                };
                self.status = OutputStatus::Idle;
                Some(Step::Test(plan))
            }
            Err(reason) => {
                self.applied(Err(Failure::new(OutputFailureReason::Invalid, reason)));
                None
            }
        }
    }

    /// The compositor's answer to the configuration out. `now` starts the confirmation.
    pub(crate) fn verdict(&mut self, verdict: Verdict, now: Instant) -> Option<Step<K>> {
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Testing => {
                self.tested(match verdict {
                    Verdict::Succeeded => Ok(()),
                    Verdict::Failed => Err(Failure::new(
                        OutputFailureReason::Refused,
                        "the compositor would refuse these changes",
                    )),
                    Verdict::Cancelled => Err(outdated()),
                });
                None
            }
            Phase::CheckingBeforeApply {
                plan,
                previous,
                confirm,
            } => match verdict {
                Verdict::Succeeded => {
                    self.phase = Phase::Applying { previous, confirm };
                    Some(Step::Apply(plan))
                }
                Verdict::Failed => {
                    self.applied(Err(Failure::new(
                        OutputFailureReason::Refused,
                        "the compositor refuses these changes",
                    )));
                    None
                }
                Verdict::Cancelled => {
                    self.applied(Err(outdated()));
                    None
                }
            },
            Phase::Applying { previous, confirm } => match verdict {
                Verdict::Succeeded if confirm.is_zero() => {
                    self.applied(Ok(()));
                    None
                }
                Verdict::Succeeded => {
                    self.confirm_end = (SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        + confirm)
                        .as_secs_f64();
                    self.status = OutputStatus::Confirming;
                    self.phase = Phase::Confirming {
                        previous,
                        deadline: now + confirm,
                    };
                    self.applied(Ok(()));
                    None
                }
                Verdict::Failed => {
                    self.applied(Err(Failure::new(
                        OutputFailureReason::Refused,
                        "the compositor failed to apply these changes",
                    )));
                    None
                }
                Verdict::Cancelled => {
                    self.applied(Err(outdated()));
                    None
                }
            },
            Phase::RollingBack { previous, attempts } => match verdict {
                Verdict::Succeeded => {
                    self.status = OutputStatus::Reverted;
                    None
                }
                Verdict::Cancelled if attempts < ROLLBACK_ATTEMPTS => {
                    self.phase = Phase::RollingBack {
                        previous: previous.clone(),
                        attempts: attempts + 1,
                    };
                    Some(Step::Restore(previous))
                }
                Verdict::Failed | Verdict::Cancelled => {
                    // the apply's attempt is long done: the log is all that tells
                    warn!("the previous outputs could not be restored");
                    self.status = OutputStatus::Idle;
                    None
                }
            },
            other => {
                self.phase = other;
                None
            }
        }
    }

    /// The config confirms the new outputs.
    pub(crate) fn confirm(&mut self) {
        if matches!(self.phase, Phase::Confirming { .. }) {
            self.phase = Phase::Idle;
            self.status = OutputStatus::Idle;
        }
    }

    /// Takes the new outputs back; `None` unless they are waiting for confirmation.
    pub(crate) fn revert(&mut self) -> Option<Step<K>> {
        let phase = std::mem::replace(&mut self.phase, Phase::Idle);
        let Phase::Confirming { previous, .. } = phase else {
            // a test or an apply that is out goes on
            self.phase = phase;
            return None;
        };
        self.phase = Phase::RollingBack {
            previous: previous.clone(),
            attempts: 1,
        };
        Some(Step::Restore(previous))
    }

    /// Reverts when the confirmation has run out at `now`.
    pub(crate) fn expire(&mut self, now: Instant) -> Option<Step<K>> {
        match self.deadline() {
            Some(deadline) if deadline <= now => self.revert(),
            _ => None,
        }
    }
}

fn outdated() -> Failure<OutputFailureReason> {
    Failure::new(OutputFailureReason::Outdated, OUTDATED)
}

const BUSY: &str = "a change is out or waits for its confirmation: confirm or revert it first";

const OUTDATED: &str = "the outputs changed meanwhile: try again";

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn book() -> Book<u32> {
        let mut book = Book::default();
        for (key, name, x) in [(1, "A-1", 0), (2, "B-1", 1920)] {
            book.head_added(key);
            book.name(&key, name.into());
            book.enabled(&key, true);
            book.position(&key, x, 0);
            book.mode_added(&key, key * 10);
            book.mode_size(&(key * 10), 1920, 1080);
            book.mode_refresh(&(key * 10), 60_000);
            book.mode_added(&key, key * 10 + 1);
            book.mode_size(&(key * 10 + 1), 1280, 720);
            book.current_mode(&key, key * 10);
        }
        book
    }

    fn staged(output: &str, change: OutputChange) -> Staged {
        let mut staged = Staged::default();
        staged.stage(OutputId(output.into()), change);
        staged
    }

    #[test]
    fn a_plan_covers_every_output_with_the_changes_on_top() {
        let plan = book()
            .plan(&staged("B-1", OutputChange::Scale(2.0)))
            .unwrap();

        assert_eq!(plan.heads.len(), 2);
        assert_eq!(plan.heads[0].1, book().current_plan().heads[0].1);
        assert_matches!(
            plan.heads[1].1,
            Target::Enabled { scale, .. } if (scale - 2.0).abs() < f64::EPSILON
        );
    }

    #[test]
    fn bad_changes_are_refused_with_a_reason() {
        let refused = |output: &str, change| book().plan(&staged(output, change)).unwrap_err();

        assert_eq!(
            refused("C-1", OutputChange::Enabled(false)),
            "no output C-1"
        );
        assert_eq!(
            refused("A-1", OutputChange::Mode(ModeId("1x1@1".into()))),
            "A-1 has no mode 1x1@1"
        );
        assert!(refused("A-1", OutputChange::Scale(0.0)).contains("above 0"));
        assert!(book().plan(&Staged::default()).is_err());
    }

    #[test]
    fn the_last_output_cannot_be_turned_off() {
        let mut staged = staged("A-1", OutputChange::Enabled(false));
        staged.stage(OutputId("B-1".into()), OutputChange::Enabled(false));

        assert_eq!(
            book().plan(&staged).unwrap_err(),
            "at least one output must stay on"
        );
    }

    #[test]
    fn modes_are_chosen_by_their_id() {
        let plan = book()
            .plan(&staged(
                "A-1",
                OutputChange::Mode(ModeId("1280x720@0".into())),
            ))
            .unwrap();

        assert_matches!(plan.heads[0].1, Target::Enabled { mode: Some(11), .. });
    }

    #[test]
    fn logical_sizes_come_from_xdg_output_or_the_scale() {
        let mut book = book();
        book.scale(&2, 2.0);
        let logical = HashMap::from([("A-1".to_owned(), ((1700, 900), 1.0))]);

        let heads = book.snapshot(&logical);

        assert_eq!((heads[0].width, heads[0].height), (1700, 900));
        assert_eq!((heads[1].width, heads[1].height), (960, 540));
    }

    #[test]
    fn a_logical_size_sent_for_another_scale_is_not_published() {
        let mut book = book();
        let stale = HashMap::from([("A-1".to_owned(), ((1700, 900), 1.0))]);
        book.scale(&1, 2.0);

        let heads = book.snapshot(&stale);

        assert_eq!((heads[0].width, heads[0].height), (960, 540));
    }

    #[test]
    fn restoring_leaves_new_outputs_alone() {
        let mut book = book();
        let previous = book.current_plan();
        book.head_added(3);
        book.name(&3, "C-1".into());
        book.head_finished(&2);

        let restored = book.restoring(&previous);

        assert_eq!(
            restored
                .heads
                .iter()
                .map(|(key, _)| *key)
                .collect::<Vec<_>>(),
            [1, 3]
        );
        assert_eq!(restored.heads[1].1, Target::Disabled);
    }

    fn plan() -> Plan<u32> {
        book()
            .plan(&staged("A-1", OutputChange::Scale(2.0)))
            .unwrap()
    }

    fn applying(confirm: Duration) -> (Transaction<u32>, Instant) {
        let now = Instant::now();
        let mut transaction = Transaction::default();
        let first = transaction.apply(Ok(plan()), book().current_plan(), confirm);
        assert_matches!(first, Some(Step::Test(_)));
        let second = transaction.verdict(Verdict::Succeeded, now);
        assert_matches!(second, Some(Step::Apply(_)));
        (transaction, now)
    }

    /// The reasons the tests and applies that ended gave, `None` for one that worked.
    fn ends<K: Clone + PartialEq>(
        transaction: &mut Transaction<K>,
    ) -> Vec<(&'static str, Option<OutputFailureReason>)> {
        transaction
            .take_ended()
            .into_iter()
            .map(|ended| match ended {
                Ended::Test(outcome) => ("test", outcome.err().map(|failure| failure.reason)),
                Ended::Apply(outcome) => ("apply", outcome.err().map(|failure| failure.reason)),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn an_apply_without_confirmation_ends_done_at_once() {
        let (mut transaction, now) = applying(Duration::ZERO);
        assert_eq!(ends(&mut transaction), []);

        assert!(transaction.verdict(Verdict::Succeeded, now).is_none());

        assert_eq!(ends(&mut transaction), [("apply", None)]);
        assert_eq!(transaction.status, OutputStatus::Idle);
        assert!(!transaction.busy());
    }

    #[test]
    fn a_confirmed_apply_is_done_when_in_effect_and_waits_for_the_confirmation() {
        let (mut transaction, now) = applying(Duration::from_secs(10));
        transaction.verdict(Verdict::Succeeded, now);
        assert_eq!(ends(&mut transaction), [("apply", None)]);
        assert_eq!(transaction.status, OutputStatus::Confirming);
        assert_eq!(transaction.deadline(), Some(now + Duration::from_secs(10)));
        assert!(transaction.expire(now + Duration::from_secs(9)).is_none());
        let mut state = OutputsState::default();
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        transaction.fill(&mut state, now, wall);
        assert!(
            (state.confirm_end - (wall + 10.0)).abs() < 1.0,
            "the end is a moment: {} at {wall}",
            state.confirm_end
        );
        let first = state.confirm_end;
        let later = now + Duration::from_secs(5);
        transaction.fill(&mut state, later, wall + 5.0);
        assert_eq!(state.confirm_end, first, "the clocks agree: it stays");
        // a suspend of 100 s: the wall clock moved on, the monotonic one didn't
        transaction.fill(&mut state, later, wall + 105.0);
        assert!((state.confirm_end - (wall + 110.0)).abs() < 1e-6);

        transaction.confirm();

        transaction.fill(&mut state, later, wall + 5.0);
        assert_eq!(state.confirm_end, 0.0, "none once it is confirmed");
        assert_eq!(transaction.status, OutputStatus::Idle);
        assert!(transaction.deadline().is_none());
        assert_eq!(ends(&mut transaction), []);
    }

    #[test]
    fn an_unconfirmed_apply_is_restored_and_reverted_is_a_state() {
        let (mut transaction, now) = applying(Duration::from_secs(10));
        transaction.verdict(Verdict::Succeeded, now);
        transaction.take_ended();

        let restore = transaction.expire(now + Duration::from_secs(10));

        assert_matches!(restore, Some(Step::Restore(_)));
        assert!(transaction.busy());
        transaction.verdict(Verdict::Succeeded, now);
        assert_eq!(transaction.status, OutputStatus::Reverted);
        assert_eq!(ends(&mut transaction), [], "the apply ended long ago");
        assert!(!transaction.busy());
    }

    #[test]
    fn a_rollback_tries_again_when_the_outputs_changed_and_then_gives_up() {
        let (mut transaction, now) = applying(Duration::from_secs(1));
        transaction.verdict(Verdict::Succeeded, now);
        transaction.revert();

        for _ in 0..2 {
            assert_matches!(
                transaction.verdict(Verdict::Cancelled, now),
                Some(Step::Restore(_))
            );
        }
        assert!(transaction.verdict(Verdict::Cancelled, now).is_none());

        assert_eq!(transaction.status, OutputStatus::Idle);
        assert!(!transaction.busy());
    }

    #[test]
    fn a_refused_test_ends_the_apply_failed_before_anything_is_applied() {
        let mut transaction = Transaction::<u32>::default();
        transaction.apply(Ok(plan()), book().current_plan(), Duration::ZERO);

        assert!(
            transaction
                .verdict(Verdict::Failed, Instant::now())
                .is_none()
        );

        assert_eq!(
            ends(&mut transaction),
            [("apply", Some(OutputFailureReason::Refused))]
        );
        assert!(!transaction.busy());
    }

    #[test]
    fn a_test_ends_done_failed_or_outdated_and_a_wrong_request_ends_invalid_at_once() {
        let mut transaction = Transaction::<u32>::default();
        transaction.test(Ok(plan()));
        assert!(transaction.busy());
        transaction.verdict(Verdict::Succeeded, Instant::now());
        assert_eq!(ends(&mut transaction), [("test", None)]);

        transaction.test(Ok(plan()));
        transaction.verdict(Verdict::Cancelled, Instant::now());
        assert_eq!(
            ends(&mut transaction),
            [("test", Some(OutputFailureReason::Outdated))]
        );

        assert!(transaction.test(Err("nothing staged".into())).is_none());
        assert_eq!(
            ends(&mut transaction),
            [("test", Some(OutputFailureReason::Invalid))]
        );
        assert!(!transaction.busy());
    }

    #[test]
    fn staging_a_property_of_an_output_that_is_off_leaves_it_off() {
        let mut book = book();
        book.enabled(&2, false);

        let plan = book.plan(&staged("B-1", OutputChange::Scale(2.0))).unwrap();

        assert_eq!(plan.heads[1].1, Target::Disabled);
    }

    #[test]
    fn a_revert_while_an_apply_is_out_leaves_the_apply_going() {
        let mut transaction = Transaction::<u32>::default();
        transaction.apply(Ok(plan()), book().current_plan(), Duration::from_secs(5));
        assert!(transaction.busy());

        assert!(transaction.revert().is_none());

        assert!(transaction.busy());
    }

    #[test]
    fn a_transaction_in_progress_ignores_a_second() {
        let mut transaction = Transaction::<u32>::default();
        transaction.test(Ok(plan()));

        assert!(transaction.test(Ok(plan())).is_none());
        assert!(
            transaction
                .apply(Ok(plan()), book().current_plan(), Duration::ZERO)
                .is_none()
        );
        assert_eq!(
            ends(&mut transaction),
            [
                ("test", Some(OutputFailureReason::NotAllowed)),
                ("apply", Some(OutputFailureReason::NotAllowed))
            ]
        );
        assert!(transaction.busy(), "the first test goes on");
    }
}
