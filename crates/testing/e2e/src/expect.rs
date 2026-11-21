//! Retrying assertions, in the manner of Playwright's `expect`.

use crate::window::{Locator, Window, list, text_of};
use crate::{retry, timeout};

/// What an assertion is about: a [`Locator`] or a `&`[`Window`].
#[derive(Debug)]
#[must_use = "nothing is checked until a matcher runs"]
pub struct Expect<T>(pub(crate) T);

/// Starts an assertion; it polls until it holds (5 s, `ATRIA_TEST_TIMEOUT_MS` overrides) and
/// fails the test with what was expected and what was last seen.
pub fn expect<T>(target: T) -> Expect<T> {
    Expect(target)
}

/// Polls `probe`; records the outcome in the window's action log and panics on failure.
fn assert_that(
    window: &Window,
    subject: &str,
    wanted: &str,
    probe: impl FnMut() -> Result<(), String>,
) {
    match retry(timeout(), probe) {
        Ok(()) => window.log.record(format!("expect {subject} {wanted}: ok")),
        Err(seen) => {
            let message = format!("expected {subject} {wanted}; last seen: {seen}");
            window.log.record(&message);
            panic!("{message}")
        }
    }
}

impl Expect<Locator> {
    /// The one matching element shows exactly `text` (see [`Locator::text`]).
    pub fn to_have_text(&self, text: &str) {
        let locator = &self.0;
        assert_that(
            locator.window(),
            &locator.describe(),
            &format!("to have text {text:?}"),
            || {
                let elements = locator.query()?;
                match elements.as_slice() {
                    [element] if text_of(element) == text => Ok(()),
                    [element] => Err(format!("text {:?}", text_of(element))),
                    [] => Err("no element".to_owned()),
                    many => Err(format!("{} elements:\n{}", many.len(), list(many))),
                }
            },
        );
    }

    /// Exactly one element matches, its window is shown, and it has a size and some opacity.
    pub fn to_be_visible(&self) {
        let locator = &self.0;
        assert_that(
            locator.window(),
            &locator.describe(),
            "to be visible",
            || {
                let elements = locator.query()?;
                let shown = locator.window_shown()?;
                match elements.as_slice() {
                    [element] if Locator::visible(element, shown) => Ok(()),
                    [element] => Err(format!("hidden:\n{}", list(std::slice::from_ref(element)))),
                    [] => Err("no element".to_owned()),
                    many => Err(format!("{} elements:\n{}", many.len(), list(many))),
                }
            },
        );
    }

    /// At least one element matches, and none can be seen. A selector that matches nothing fails:
    /// use [`Expect::to_be_absent`] when the element is meant not to exist.
    pub fn to_be_hidden(&self) {
        let locator = &self.0;
        assert_that(
            locator.window(),
            &locator.describe(),
            "to be hidden",
            || {
                let elements = locator.query()?;
                if elements.is_empty() {
                    return Err("no element (use to_be_absent when it should not exist)".to_owned());
                }
                let shown = locator.window_shown()?;
                let seen: Vec<_> = elements
                    .into_iter()
                    .filter(|element| Locator::visible(element, shown))
                    .collect();
                if seen.is_empty() {
                    Ok(())
                } else {
                    Err(format!("visible:\n{}", list(&seen)))
                }
            },
        );
    }

    /// No element matches.
    pub fn to_be_absent(&self) {
        let locator = &self.0;
        assert_that(
            locator.window(),
            &locator.describe(),
            "to be absent",
            || {
                let elements = locator.query()?;
                if elements.is_empty() {
                    Ok(())
                } else {
                    Err(format!("{} elements:\n{}", elements.len(), list(&elements)))
                }
            },
        );
    }

    /// Exactly `count` elements match.
    pub fn to_have_count(&self, count: usize) {
        let locator = &self.0;
        assert_that(
            locator.window(),
            &locator.describe(),
            &format!("to have count {count}"),
            || {
                let found = locator.query()?.len();
                if found == count {
                    Ok(())
                } else {
                    Err(format!("{found} elements"))
                }
            },
        );
    }
}

impl Expect<&'_ Window> {
    /// The window exists and is shown.
    pub fn to_be_shown(&self) {
        let window = self.0;
        assert_that(window, &window.describe(), "to be shown", || {
            match window.try_stats()? {
                Some(stats) if stats.shown => Ok(()),
                Some(_) => Err("hidden".to_owned()),
                None => Err("no such window".to_owned()),
            }
        });
    }

    /// The compositor has given the window the keyboard. A key sent before that goes to whatever
    /// had it, and sway gives a layer surface the keyboard a moment after it maps. Plugs in the
    /// virtual keyboard first: the seat has none until a device exists.
    pub fn to_have_keyboard(&self) {
        let window = self.0;
        crate::shell::plug_devices();
        assert_that(
            window,
            &window.describe(),
            "to have the keyboard",
            || match window.try_stats()? {
                Some(stats) if stats.keyboard_focused => Ok(()),
                Some(_) => Err("not given the keyboard".to_owned()),
                None => Err("no such window".to_owned()),
            },
        );
    }

    /// The shell lists the window and it is hidden. A window the shell does not list fails: use
    /// [`Expect::to_be_absent`] when it is meant not to exist.
    pub fn to_be_hidden(&self) {
        let window = self.0;
        assert_that(
            window,
            &window.describe(),
            "to be hidden",
            || match window.try_stats()? {
                Some(stats) if stats.shown => Err("shown".to_owned()),
                Some(_) => Ok(()),
                None => {
                    Err("no such window (use to_be_absent when it should not exist)".to_owned())
                }
            },
        );
    }

    /// The shell lists no such window.
    pub fn to_be_absent(&self) {
        let window = self.0;
        assert_that(
            window,
            &window.describe(),
            "to be absent",
            || match window.try_stats()? {
                Some(stats) => Err(if stats.shown {
                    "shown"
                } else {
                    "listed, hidden"
                }
                .to_owned()),
                None => Ok(()),
            },
        );
    }
}
