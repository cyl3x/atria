use super::State;
use crate::window::LayerWindow;
use smithay_client_toolkit::dispatch2::Dispatch2;
use std::{
    mem,
    rc::Weak,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_seat::WlSeat, wl_surface::WlSurface},
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_token_v1::{
    self, XdgActivationTokenV1,
};

/// How long a request for an xdg-activation token waits for the compositor's answer; a token
/// that comes later is dropped.
const TOKEN_TIMEOUT: Duration = Duration::from_millis(200);

/// How long after a button press, key press or touch down its serial still goes into a token
/// request. The
/// compositor keeps the serials it sent a client for as long as other events don't push them out,
/// and a request with a serial it no longer has gets a token that activates nothing.
const PRESS_FRESH: Duration = Duration::from_secs(10);

/// A request for an xdg-activation token that the compositor hasn't answered.
pub(super) struct PendingToken {
    id: u32,
    deadline: Instant,
    done: Box<dyn FnOnce(Option<String>)>,
}

/// The last button press, key press or touch down.
pub(super) struct Press {
    pub(super) serial: u32,
    pub(super) at: Instant,
    /// The surface that had the pointer or the keyboard for it; `None` for a touch, which the
    /// compositor doesn't count as focus for a token.
    pub(super) surface: Option<WlSurface>,
}

/// User data of a request for an xdg-activation token: its place in `State::tokens`.
pub(crate) struct TokenId(u32);

impl Dispatch2<XdgActivationTokenV1, State> for TokenId {
    fn event(
        &self,
        state: &mut State,
        proxy: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.token_issued(self.0, token);
            proxy.destroy();
        }
    }
}

impl State {
    /// Records a button press, key press or touch down with `serial`, on `surface` where it had
    /// the pointer or the keyboard: a popup's grab, a copy and a token request take its serial.
    pub(super) fn note_press(&mut self, serial: u32, surface: Option<WlSurface>) {
        self.shared.input_serial.set(Some(serial));
        self.press = Some(Press {
            serial,
            at: Instant::now(),
            surface,
        });
    }

    /// Asks the compositor for an xdg-activation token for `weak`'s window, and calls `done` with
    /// it, or with `None` when the compositor has no xdg-activation or doesn't answer within
    /// [`TOKEN_TIMEOUT`]. The request carries the seat and serial of the last press, and the
    /// surface it went to, while that press is fresh and the surface belongs to the window and
    /// still has the pointer or the keyboard: the compositor then lets the token raise a window
    /// (sway only marks it urgent otherwise). Without them the token still places the window of
    /// the application it is given to.
    pub(super) fn request_token(
        &mut self,
        weak: &Weak<LayerWindow>,
        done: Box<dyn FnOnce(Option<String>)>,
    ) {
        let Some(activation) = &self.activation else {
            done(None);
            return;
        };
        let id = self.next_token;
        self.next_token = self.next_token.wrapping_add(1);
        let token = activation.get_activation_token(&self.qh, TokenId(id));
        if let Some((seat, serial, surface)) = self.fresh_press(weak) {
            token.set_serial(serial, seat);
            if let Some(surface) = surface {
                token.set_surface(surface);
            }
        }
        token.commit();
        self.tokens.push(PendingToken {
            id,
            deadline: Instant::now() + TOKEN_TIMEOUT,
            done,
        });
    }

    /// The seat, serial and surface for a token request of `weak`'s window; see
    /// [`request_token`](Self::request_token).
    fn fresh_press(&self, weak: &Weak<LayerWindow>) -> Option<(&WlSeat, u32, Option<&WlSurface>)> {
        let (seat, press) = (self.seat.as_ref()?, self.press.as_ref()?);
        if press.at.elapsed() > PRESS_FRESH {
            return None;
        }
        let serial = press.serial;
        let Some(surface) = &press.surface else {
            return Some((seat, serial, None));
        };
        let ours = self
            .surfaces
            .iter()
            .any(|ours| ours.is(surface) && ours.shows(weak));
        let focused = self.keyboard_surface.as_ref() == Some(surface)
            || self
                .pointer
                .as_ref()
                .and_then(|pointer| pointer.entered.as_ref())
                .is_some_and(|(entered, _)| entered == surface);
        (ours && focused).then_some((seat, serial, Some(surface)))
    }

    /// The compositor issued the token of request `id`.
    fn token_issued(&mut self, id: u32, token: String) {
        let Some(index) = self.tokens.iter().position(|pending| pending.id == id) else {
            return;
        };
        (self.tokens.swap_remove(index).done)(Some(token));
    }

    /// Answers the requests for a token that waited too long with none.
    pub(crate) fn expire_tokens(&mut self) {
        let now = Instant::now();
        let (expired, waiting) = mem::take(&mut self.tokens)
            .into_iter()
            .partition(|pending: &PendingToken| pending.deadline <= now);
        self.tokens = waiting;
        for pending in expired {
            tracing::debug!("the compositor didn't answer a request for an activation token");
            (pending.done)(None);
        }
    }

    /// How long until the oldest request for a token gives up, if one waits.
    pub(crate) fn token_wait_in(&self) -> Option<Duration> {
        let now = Instant::now();
        self.tokens
            .iter()
            .map(|pending| pending.deadline.saturating_duration_since(now))
            .min()
    }
}
