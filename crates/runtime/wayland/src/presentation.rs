//! Whether a window's frames reach the screen: `wp_presentation` feedback for each frame drawn
//! while someone waits, and where none comes (the compositor lacks the protocol, or the frame has
//! no damage, so nothing is presented) the frame's callback, which compositors send a surface they
//! show and hold back from one they don't. A frame the compositor discards (a later frame took
//! its place) leaves the wait to the later one; only the surface's end tells a waiter its frames
//! were discarded.

use std::mem;

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, QueueHandle, protocol::wl_surface::WlSurface};
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::{
    self, WpPresentationFeedback,
};

use crate::state::State;

/// What became of the frames a window drew while a hook of
/// [`Handle::after_presented`](crate::Handle::after_presented) waited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    /// One of them was presented on an output.
    Presented,
    /// The window's surface went before one was.
    Discarded,
}

/// A hook of [`Handle::after_presented`](crate::Handle::after_presented).
pub(crate) type PresentedHook = Box<dyn FnOnce(Presentation)>;

/// The hooks that wait for a frame of one window to be presented, and the numbers of the frames
/// drawn for them. UI thread only.
#[derive(Default)]
pub(crate) struct Waiters {
    /// The number the next frame drawn for a hook gets.
    next: u64,
    /// Each hook with the number of the first frame that counts for it: frames drawn before it
    /// began waiting show what the window showed before.
    hooks: Vec<(u64, PresentedHook)>,
}

impl Waiters {
    pub(crate) fn add(&mut self, hook: PresentedHook) {
        self.hooks.push((self.next, hook));
    }

    /// The number of the frame being drawn, if a hook waits: its presentation is followed then,
    /// and nobody waiting costs nothing.
    pub(crate) fn frame(&mut self) -> Option<u64> {
        if self.hooks.is_empty() {
            return None;
        }
        let frame = self.next;
        self.next = self.next.wrapping_add(1);
        Some(frame)
    }

    /// Frame `frame` was presented: the hooks it counts for, taken out.
    pub(crate) fn presented(&mut self, frame: u64) -> Vec<PresentedHook> {
        let (done, waiting): (Vec<_>, Vec<_>) = mem::take(&mut self.hooks)
            .into_iter()
            .partition(|(first, _)| *first <= frame);
        self.hooks = waiting;
        done.into_iter().map(|(_, hook)| hook).collect()
    }

    /// The window's surface went: every hook, since none of its frames is presented now.
    pub(crate) fn discarded(&mut self) -> Vec<PresentedHook> {
        mem::take(&mut self.hooks)
            .into_iter()
            .map(|(_, hook)| hook)
            .collect()
    }
}

/// User data of a frame's `wp_presentation_feedback`: the surface it was committed to, and its
/// number.
pub(crate) struct Followed {
    pub(crate) surface: WlSurface,
    pub(crate) frame: u64,
}

impl Dispatch2<WpPresentationFeedback, State> for Followed {
    fn event(
        &self,
        state: &mut State,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        // `discarded`: a later frame took its place, whose feedback tells, or the surface went,
        // which the platform tells itself; `sync_output` names the output, which nothing needs
        if let wp_presentation_feedback::Event::Presented { .. } = event {
            state.frame_presented(&self.surface, self.frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;

    /// A hook that writes its outcome to the returned cell.
    fn hook() -> (PresentedHook, Rc<RefCell<Option<Presentation>>>) {
        let told = Rc::new(RefCell::new(None));
        let cell = Rc::clone(&told);
        (
            Box::new(move |outcome| *cell.borrow_mut() = Some(outcome)),
            told,
        )
    }

    fn run(hooks: Vec<PresentedHook>, outcome: Presentation) {
        for hook in hooks {
            hook(outcome);
        }
    }

    #[test]
    fn a_frame_drawn_after_the_wait_began_and_presented_ends_it() {
        let mut waiters = Waiters::default();
        let (first, told) = hook();
        waiters.add(first);
        let frame = waiters.frame().expect("a hook waits");
        run(waiters.presented(frame), Presentation::Presented);
        assert_eq!(*told.borrow(), Some(Presentation::Presented));
        assert_eq!(waiters.frame(), None, "nobody waits now");
    }

    #[test]
    fn a_frame_drawn_before_the_wait_began_does_not_count() {
        let mut waiters = Waiters::default();
        let (early, _) = hook();
        waiters.add(early);
        let before = waiters.frame().expect("a hook waits");
        let (late, told) = hook();
        waiters.add(late);
        assert_eq!(waiters.presented(before).len(), 1, "the early hook only");
        assert_eq!(*told.borrow(), None);
        let after = waiters.frame().expect("the late hook waits");
        run(waiters.presented(after), Presentation::Presented);
        assert_eq!(*told.borrow(), Some(Presentation::Presented));
    }

    #[test]
    fn a_discarded_frame_leaves_the_wait_to_the_frame_that_took_its_place() {
        let mut waiters = Waiters::default();
        let (waiting, told) = hook();
        waiters.add(waiting);
        let _discarded = waiters.frame().expect("a hook waits");
        let later = waiters.frame().expect("it still waits");
        assert_eq!(*told.borrow(), None);
        run(waiters.presented(later), Presentation::Presented);
        assert_eq!(*told.borrow(), Some(Presentation::Presented));
    }

    #[test]
    fn the_surface_going_tells_every_hook_its_frames_were_discarded() {
        let mut waiters = Waiters::default();
        let (one, first) = hook();
        let (two, second) = hook();
        waiters.add(one);
        let frame = waiters.frame().expect("a hook waits");
        waiters.add(two);
        run(waiters.discarded(), Presentation::Discarded);
        assert_eq!(*first.borrow(), Some(Presentation::Discarded));
        assert_eq!(*second.borrow(), Some(Presentation::Discarded));
        assert!(
            waiters.presented(frame).is_empty(),
            "late feedback finds nobody"
        );
    }

    #[test]
    fn nobody_waiting_numbers_no_frame() {
        let mut waiters = Waiters::default();
        assert_eq!(waiters.frame(), None);
        assert!(waiters.presented(0).is_empty());
    }

    #[test]
    fn without_the_protocol_the_frame_callback_of_a_frame_drawn_for_the_wait_ends_it() {
        // the frame callback stands in for the feedback: the number the commit took comes back
        // with it, and one of a frame from before the wait counts for nobody
        let mut waiters = Waiters::default();
        let (early, _) = hook();
        waiters.add(early);
        let earlier_callback = waiters.frame().expect("a hook waits");
        run(waiters.presented(earlier_callback), Presentation::Presented);
        let (waiting, told) = hook();
        waiters.add(waiting);
        assert!(waiters.presented(earlier_callback).is_empty());
        let callback = waiters.frame().expect("a hook waits");
        run(waiters.presented(callback), Presentation::Presented);
        assert_eq!(*told.borrow(), Some(Presentation::Presented));
    }
}
