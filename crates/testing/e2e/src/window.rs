//! A window of the shell under test and the locators that find its elements.

use std::sync::Arc;
use std::time::{Duration, Instant};

use atria_headless_input::Button;
use atria_ipc::{Element, ErrorCode, PointerAt, Request, Response, Selector, Stats, WindowStats};

use crate::shell::{Log, Pointer};
use crate::{POLL, pause, place, request, retry, stats, timeout};

/// How long the pointer gets to show up in a window after a move.
const REACH: Duration = Duration::from_secs(2);
/// How long an element must keep its geometry when its window draws no frame in between.
const STILL: Duration = Duration::from_millis(50);
/// How often a hover reads the window afresh and moves again when it missed.
const ATTEMPTS: u32 = 3;

/// The namespace of the runtime's error window. It is no window of the config, so the shell's
/// stats list none and its element queries refuse the name while it is gone.
const ERROR_WINDOW: &str = "atria-error";

/// A window by its layer-shell namespace, on one output if named. Cheap to clone; it asks the shell
/// afresh every time.
#[derive(Clone, Debug)]
pub struct Window {
    pub(crate) namespace: String,
    pub(crate) output: Option<String>,
    pub(crate) log: Arc<Log>,
}

impl Window {
    /// Narrows to the instance on the output `name`, for a window that exists on every output.
    #[must_use]
    pub fn on_output(mut self, name: &str) -> Self {
        self.output = Some(name.to_owned());
        self
    }

    /// The shell's numbers for this window; `None` while the shell lists none. Fails the test when
    /// the shell does not answer, so a crashed shell is never read as a window that is not there.
    pub fn stats(&self) -> Option<WindowStats> {
        self.try_stats().unwrap_or_else(|error| self.fail(&error))
    }

    /// [`stats`](Self::stats) that reports a shell that does not answer, for a probe that retries.
    pub(crate) fn try_stats(&self) -> Result<Option<WindowStats>, String> {
        if self.namespace == ERROR_WINDOW {
            // there while it has elements
            let elements = self.locator(Selector::default()).query()?;
            return Ok((!elements.is_empty()).then(|| WindowStats {
                namespace: self.namespace.clone(),
                shown: true,
                ..WindowStats::default()
            }));
        }
        self.listed_in(stats())
    }

    /// This window in the shell's answer to a stats request: an answer that failed stays a
    /// failure, and only an answer that lacks the window says it is not there.
    fn listed_in(&self, answer: Result<Stats, String>) -> Result<Option<WindowStats>, String> {
        Ok(self.find(&answer?).cloned())
    }

    /// Whether the compositor has given the keyboard to this window now; `false` while the shell
    /// lists none.
    pub fn keyboard_focused(&self) -> bool {
        self.stats().is_some_and(|stats| stats.keyboard_focused)
    }

    /// Waits until the shell lists the window. A window of the deferred half of a two-step
    /// startup is listed once that half has compiled, so a test that times how fast such a
    /// window opens waits here first: an open that arrives earlier waits for the compile.
    pub fn wait_until_listed(&self) {
        let listed = retry(timeout(), || {
            self.try_stats()?
                .map(drop)
                .ok_or_else(|| "not listed".to_owned())
        });
        if let Err(seen) = listed {
            self.fail(&format!("the shell does not list the window: {seen}"));
        }
    }

    /// Every element of the window, popups included.
    ///
    /// # Errors
    ///
    /// When the shell does not answer or refuses the window's name.
    pub fn elements(&self) -> Result<Vec<Element>, String> {
        self.locator(Selector::default()).query()
    }

    /// The element whose `accessible-id` is `id`.
    pub fn id(&self, id: &str) -> Locator {
        self.locator(Selector {
            id: Some(id.to_owned()),
            ..Selector::default()
        })
    }

    /// The elements with this accessible label.
    pub fn label(&self, label: &str) -> Locator {
        self.locator(Selector {
            label: Some(label.to_owned()),
            ..Selector::default()
        })
    }

    /// The elements with this accessible role (`button`, `text`, `text-input`, …).
    pub fn role(&self, role: &str) -> Locator {
        self.locator(Selector {
            role: Some(role.to_owned()),
            ..Selector::default()
        })
    }

    fn locator(&self, selector: Selector) -> Locator {
        Locator {
            window: self.clone(),
            selector,
        }
    }

    /// This window in a snapshot of the shell's stats: the named output's, else a shown one.
    pub(crate) fn find<'a>(&self, stats: &'a Stats) -> Option<&'a WindowStats> {
        let mut mine = stats.windows.iter().filter(|window| {
            window.namespace == self.namespace
                && self
                    .output
                    .as_ref()
                    .is_none_or(|name| window.output.as_ref() == Some(name))
        });
        let first = mine.next()?;
        Some(if first.shown {
            first
        } else {
            mine.find(|window| window.shown).unwrap_or(first)
        })
    }

    fn fail(&self, message: &str) -> ! {
        let message = format!("{}: {message}", self.describe());
        self.log.record(&message);
        panic!("{message}")
    }

    pub(crate) fn describe(&self) -> String {
        match &self.output {
            Some(output) => format!("{} on {output}", self.namespace),
            None => self.namespace.clone(),
        }
    }
}

/// Elements of a window, found again by every use: windows reflow and rows come and go. Slint's
/// search leaves out an element scrolled entirely out of view.
#[derive(Clone, Debug)]
pub struct Locator {
    window: Window,
    selector: Selector,
}

impl Locator {
    /// Only elements that also have this accessible label.
    #[must_use]
    pub fn with_label(mut self, label: &str) -> Self {
        self.selector.label = Some(label.to_owned());
        self
    }

    /// Only elements that also have this accessible role.
    #[must_use]
    pub fn with_role(mut self, role: &str) -> Self {
        self.selector.role = Some(role.to_owned());
        self
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    pub(crate) fn describe(&self) -> String {
        let fields = [
            ("id", &self.selector.id),
            ("label", &self.selector.label),
            ("role", &self.selector.role),
        ];
        let set = fields
            .iter()
            .filter_map(|(key, value)| value.as_ref().map(|value| format!("{key}={value:?}")));
        std::iter::once(self.window.describe())
            .chain(set)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// What matches now, and the window's shown state, for the expectations.
    pub(crate) fn query(&self) -> Result<Vec<Element>, String> {
        let answer = atria_ipc::send(&Request::Elements {
            namespace: self.window.namespace.clone(),
            selector: self.selector.clone(),
            output: self.window.output.clone(),
        })
        .map_err(|error| error.to_string())?;
        match answer {
            Response::Ok { elements, .. } => Ok(elements),
            Response::Error {
                code: ErrorCode::NotFound,
                ..
            } if self.window.namespace == ERROR_WINDOW => Ok(Vec::new()),
            Response::Error { message, hints, .. } => Err(format!("{message} {}", hints.join(" "))),
            other @ Response::Pending => Err(format!("unexpected answer to elements: {other:?}")),
        }
    }

    /// Whether the window of this locator is listed and shown.
    pub(crate) fn window_shown(&self) -> Result<bool, String> {
        Ok(self.window.try_stats()?.is_some_and(|window| window.shown))
    }

    /// Whether `element` can be seen: its window is `shown`, and it has a size and some opacity.
    pub(crate) fn visible(element: &Element, shown: bool) -> bool {
        element.opacity > 0.0 && element.width > 0.0 && element.height > 0.0 && shown
    }

    /// How many elements match now. Fails the test when the shell does not answer or refuses the
    /// query (a namespace it does not list), so a crashed shell or a misspelled window is never
    /// read as no element.
    pub fn count(&self) -> usize {
        self.counted(self.query())
    }

    fn counted(&self, answer: Result<Vec<Element>, String>) -> usize {
        answer.map_or_else(|error| self.fail(&error), |elements| elements.len())
    }

    /// The one element that matches, waiting until there is one.
    ///
    /// Fails the test at once when several match (the selector is ambiguous), and after the
    /// timeout when none does.
    pub fn element(&self) -> Element {
        let mut found = retry(timeout(), || {
            let elements = self.query()?;
            if elements.is_empty() {
                Err("no element matches".to_owned())
            } else {
                Ok(elements)
            }
        })
        .unwrap_or_else(|seen| self.fail(&seen));
        if found.len() > 1 {
            self.fail(&format!(
                "{} elements match, make the selector unique:\n{}",
                found.len(),
                list(&found)
            ));
        }
        found.remove(0)
    }

    /// The element once it holds still: its geometry is the same in two reads with a frame of its
    /// window between them (or [`STILL`] apart when the window draws none), so a slide or a window
    /// that is still opening is waited out before an action aims at it. Fails the test when it
    /// keeps moving past the timeout.
    fn settled(&self) -> Element {
        let frame = || self.window.stats().and_then(|window| window.last_frame_ns);
        let mut last = self.element();
        let mut frame_then = frame();
        let mut since = Instant::now();
        let deadline = Instant::now() + timeout();
        loop {
            pause(POLL);
            let now = self.element();
            let frame_now = frame();
            if (now.x, now.y, now.width, now.height) != (last.x, last.y, last.width, last.height) {
                (last, frame_then, since) = (now.clone(), frame_now, Instant::now());
            } else if frame_now != frame_then || since.elapsed() >= STILL {
                return now;
            }
            if Instant::now() >= deadline {
                self.fail(&format!("it kept moving: {now:?}"));
            }
        }
    }

    /// The text it shows: the value of a text input, else the accessible label (a text's own text
    /// unless the config says otherwise).
    pub fn text(&self) -> String {
        text_of(&self.element())
    }

    /// Its accessible value (what is typed into a text input).
    pub fn value(&self) -> String {
        self.element().value
    }

    /// Its accessible label.
    pub fn label(&self) -> String {
        self.element().label
    }

    /// Runs the element's accessible default action over IPC, for what real input can't reach.
    pub fn activate(&self) {
        let _slow = self.window.log.act(format!("activate {}", self.describe()));
        if let Err(error) = request(&Request::Activate {
            namespace: self.window.namespace.clone(),
            selector: self.selector.clone(),
            output: self.window.output.clone(),
        }) {
            self.fail(&format!("activate: {error}"));
        }
    }

    /// Taps the element's centre with a finger put into the shell's touch path over IPC, since the
    /// headless compositor has no touch device. Needs a shell started with `ATRIA_TEST_MODE=1`,
    /// which [`Shell`](crate::Shell) does. The finger goes down and up in the shell's window at
    /// once; the compositor sees none of it.
    pub fn tap(&self) {
        let _slow = self.window.log.act(format!("tap {}", self.describe()));
        let element = self.settled();
        #[expect(clippy::cast_possible_truncation, reason = "a point in a window")]
        let (x, y) = (
            (element.x + element.width / 2.0) as i32,
            (element.y + element.height / 2.0) as i32,
        );
        if let Err(error) = request(&Request::Tap {
            namespace: self.window.namespace.clone(),
            x,
            y,
        }) {
            self.fail(&format!("tap: {error}"));
        }
    }

    /// Clicks the element's centre with the real pointer, after [`hover`](Self::hover).
    pub fn click(&self) {
        self.hover();
        Pointer::new(&self.window.log).click();
    }

    /// Clicks the element's centre with `button`.
    pub fn click_with(&self, button: Button) {
        self.hover();
        Pointer::new(&self.window.log).click_with(button);
    }

    /// Clicks the left button at a fraction of the element's width and height (`0.25, 0.5` is a
    /// quarter along, halfway down).
    pub fn click_at(&self, across: f64, down: f64) {
        self.hover_at(across, down);
        Pointer::new(&self.window.log).click();
    }

    /// Turns the real wheel by `notches` over the element's centre, after
    /// [`hover`](Self::hover); a positive count scrolls down.
    pub fn scroll(&self, notches: i32) {
        self.hover();
        Pointer::new(&self.window.log).scroll(notches);
    }

    /// Moves the real pointer onto the element's centre.
    ///
    /// The window's place on its output is estimated from what it asked the compositor for. The
    /// pointer moves to where the element's centre would be, and the window says where it felt the
    /// pointer; if that differs by more than a pixel the estimate is corrected by the difference
    /// and the pointer moves again. A window that resizes or moves under the move (a centred
    /// notification as its content arrives) misses the pointer; the element, the window and the
    /// estimate are then read afresh and the move tried again, up to three times. A window
    /// the pointer never reaches fails the test.
    pub fn hover(&self) {
        self.hover_at(0.5, 0.5);
    }

    /// As [`hover`](Self::hover), at a fraction of the element's width and height instead of its
    /// centre.
    pub fn hover_at(&self, across: f64, down: f64) {
        self.hover_via(across, down, &|_target| {});
    }

    /// As [`hover_at`](Self::hover_at), but `approach` is handed the estimated point of the
    /// element on the layout once it holds still, and moves the pointer there itself (a glide a
    /// recording shows); the move that follows corrects what the estimate missed.
    pub fn hover_via(&self, across: f64, down: f64, approach: &dyn Fn((i32, i32))) {
        for attempt in 1..=ATTEMPTS {
            match self.try_hover_at(across, down, approach) {
                Ok(()) => return,
                Err(seen) if attempt == ATTEMPTS => self.fail(&seen),
                Err(seen) => self.window.log.record(format!(
                    "{}: hover attempt {attempt} failed: {seen}",
                    self.describe()
                )),
            }
        }
    }

    fn try_hover_at(
        &self,
        across: f64,
        down: f64,
        approach: &dyn Fn((i32, i32)),
    ) -> Result<(), String> {
        let element = self.settled();
        let centre = (
            element.x + element.width * across,
            element.y + element.height * down,
        );
        let (all, window) = retry(timeout(), || {
            let all = stats()?;
            match self.window.find(&all) {
                Some(window) if window.shown => Ok((all.windows.clone(), window.clone())),
                _ => Err("the window is not shown".to_owned()),
            }
        })
        .unwrap_or_else(|seen| self.fail(&format!("cannot reach it with the pointer: {seen}")));
        let outputs = place::outputs().unwrap_or_else(|error| self.fail(&error));
        let estimate = place::origin(&window, &all, &outputs)
            .unwrap_or_else(|error| self.fail(&format!("cannot place the window: {error}")));
        let mut origin = (f64::from(estimate.0), f64::from(estimate.1));
        let pointer = Pointer::new(&self.window.log);
        #[expect(clippy::cast_possible_truncation, reason = "a point on a screen")]
        approach((
            (origin.0 + centre.0).round() as i32,
            (origin.1 + centre.1).round() as i32,
        ));
        for _ in 0..2 {
            let target = ((origin.0 + centre.0).round(), (origin.1 + centre.1).round());
            let before = self.window.stats().and_then(|window| window.pointer);
            #[expect(clippy::cast_possible_truncation, reason = "a point on a screen")]
            let target_px = (target.0 as i32, target.1 as i32);
            // a move onto where the pointer already is sends the window no event
            let unmoved = Pointer::is_at(target_px.0, target_px.1);
            pointer.move_to(target_px.0, target_px.1);
            let felt = self.pointer_in_window(before, centre, unmoved).map_err(|seen| {
                format!(
                    "the pointer never reached the window: moved to {target:?} for element centre \
                     {centre:?}, estimated origin {estimate:?}, placement {:?}: {seen}",
                    window.placement
                )
            })?;
            if (felt.x - centre.0).abs() <= 1.0 && (felt.y - centre.1).abs() <= 1.0 {
                self.window.log.record(format!(
                    "pointer on {}: estimated origin {estimate:?}, settled at {origin:?}",
                    self.describe()
                ));
                eprintln!(
                    "e2e pointer on {}: estimated origin {estimate:?}, corrected to {origin:?}",
                    self.describe()
                );
                return Ok(());
            }
            origin = (target.0 - felt.x, target.1 - felt.y);
        }
        Err(format!(
            "the pointer did not settle on the element's centre {centre:?}; origin estimate \
             {estimate:?}, last correction {origin:?}"
        ))
    }

    /// Where the window felt the pointer after a move: at `expected`, or anywhere new, or where it
    /// was before when the move was onto the point the pointer already sat on (`unmoved`).
    fn pointer_in_window(
        &self,
        before: Option<PointerAt>,
        expected: (f64, f64),
        unmoved: bool,
    ) -> Result<PointerAt, String> {
        retry(REACH, || {
            let felt = self.window.try_stats()?.and_then(|window| window.pointer);
            match felt {
                Some(at)
                    if (at.x - expected.0).abs() <= 1.0 && (at.y - expected.1).abs() <= 1.0 =>
                {
                    Ok(at)
                }
                Some(at) if Some(at) != before || unmoved => Ok(at),
                _ => Err(format!("it felt {felt:?}")),
            }
        })
    }

    fn fail(&self, message: &str) -> ! {
        let message = format!("{}: {message}", self.describe());
        self.window.log.record(&message);
        panic!("{message}")
    }
}

/// The text of an element: a text input's value, else its label.
pub(crate) fn text_of(element: &Element) -> String {
    if element.role == "text-input" {
        element.value.clone()
    } else {
        element.label.clone()
    }
}

/// One line per element: role, id, label and geometry.
pub(crate) fn list(elements: &[Element]) -> String {
    elements
        .iter()
        .map(|element| {
            format!(
                "  {} id={:?} label={:?} at {},{} {}x{}",
                element.role,
                element.id,
                element.label,
                element.x,
                element.y,
                element.width,
                element.height
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::Log;
    use std::assert_matches;

    fn window() -> Window {
        Window {
            namespace: "bar".to_owned(),
            output: None,
            log: Arc::new(Log::new()),
        }
    }

    fn listed(namespace: &str) -> Stats {
        Stats {
            windows: vec![WindowStats {
                namespace: namespace.to_owned(),
                shown: true,
                ..WindowStats::default()
            }],
            ..Stats::default()
        }
    }

    #[test]
    fn a_shell_that_does_not_answer_is_not_a_window_that_is_absent() {
        let dead = Err("no atria runs on wayland-1".to_owned());
        assert!(window().listed_in(dead).is_err());
    }

    #[test]
    fn an_answer_without_the_window_says_it_is_not_there() {
        assert_matches!(window().listed_in(Ok(listed("dock"))), Ok(None));
        assert_matches!(window().listed_in(Ok(listed("bar"))), Ok(Some(_)));
    }

    #[test]
    #[should_panic(expected = "no atria runs")]
    fn counting_against_a_shell_that_does_not_answer_fails_the_test() {
        let locator = window().id("clock");
        locator.counted(Err("no atria runs on wayland-1".to_owned()));
    }

    #[test]
    fn counting_counts_the_elements_of_an_answer() {
        let locator = window().id("clock");
        assert_eq!(locator.counted(Ok(Vec::new())), 0);
        assert_eq!(locator.counted(Ok(vec![Element::default(); 2])), 2);
    }
}
