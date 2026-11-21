//! The pairing agent, `org.bluez.Agent1`: BlueZ asks it to confirm, enter, or show a code, or to
//! authorize a device. Each question goes to the run as an [`AgentEvent`]; a question that needs an
//! answer waits for the one the UI gives through an action.

use std::fmt;

use tokio::sync::{mpsc, oneshot};
use zbus::OwnedObjectPath;

use crate::state::RequestKind;

/// Where the agent is served on the service's connection.
pub(crate) const PATH: &str = "/org/atria/bluetooth/agent";
/// Every pairing method BlueZ knows: comparing a passkey where both sides have a display, typing
/// one on whichever side has the keyboard, a PIN for devices from before Bluetooth 2.1, and Just
/// Works only with devices that can neither show nor take a code. `NoInputNoOutput` would make
/// every pairing Just Works, unauthenticated, keyboards included.
pub(crate) const CAPABILITY: &str = "KeyboardDisplay";
/// The longest PIN code Bluetooth allows.
const PIN_CODE: usize = 16;
/// Passkeys have six digits.
const PASSKEY: u32 = 999_999;

/// An answer to the pairing agent. Its `Debug` doesn't show the passkey or PIN code, so they can't
/// reach a log.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Answer {
    /// Yes: the passkeys match, the device may pair or use the service. For a code being shown,
    /// closes it.
    Accept,
    /// No. For a code being shown, cancels the pairing.
    Reject,
    /// The passkey shown on the device, from 0 to 999999.
    Passkey(u32),
    /// The PIN code, 1 to 16 ASCII characters.
    PinCode(String),
}

impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Accept => f.write_str("Accept"),
            Self::Reject => f.write_str("Reject"),
            Self::Passkey(_) => f.write_str("Passkey(<redacted>)"),
            Self::PinCode(_) => f.write_str("PinCode(<redacted>)"),
        }
    }
}

/// Whether `pin_code` is one BlueZ takes: 1 to 16 ASCII characters.
pub(crate) fn valid_pin_code(pin_code: &str) -> bool {
    (1..=PIN_CODE).contains(&pin_code.len()) && pin_code.is_ascii()
}

/// What the agent hands the run.
#[derive(Debug)]
pub(crate) enum AgentEvent {
    /// A question about the device at `device`. `answer` is `None` for one that only shows
    /// something; BlueZ isn't waiting for it.
    Request {
        device: OwnedObjectPath,
        kind: RequestKind,
        answer: Option<oneshot::Sender<Answer>>,
    },
    /// BlueZ stopped waiting for the answer: the pairing ended, or timed out.
    Cancel,
    /// BlueZ dropped the agent.
    Release,
}

/// The errors BlueZ expects from an agent.
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.bluez.Error")]
pub(crate) enum Refusal {
    #[zbus(error)]
    ZBus(zbus::Error),
    Rejected(String),
    Canceled(String),
}

fn rejected() -> Refusal {
    Refusal::Rejected("rejected by the user".into())
}

fn canceled() -> Refusal {
    Refusal::Canceled("the request ended unanswered".into())
}

/// The interface object; it lives in the run's connection's object server.
#[derive(Debug)]
pub(crate) struct Agent {
    events: mpsc::Sender<AgentEvent>,
}

impl Agent {
    pub(crate) fn new(events: mpsc::Sender<AgentEvent>) -> Self {
        Self { events }
    }

    /// Hands the question to the run and waits for the answer.
    async fn ask(&self, device: OwnedObjectPath, kind: RequestKind) -> Result<Answer, Refusal> {
        let (sender, answer) = oneshot::channel();
        self.tell(AgentEvent::Request {
            device,
            kind,
            answer: Some(sender),
        })
        .await;
        // a dropped sender: cancelled, replaced by another question, or the run ended
        answer.await.map_err(|_dropped| canceled())
    }

    async fn show(&self, device: OwnedObjectPath, kind: RequestKind) {
        self.tell(AgentEvent::Request {
            device,
            kind,
            answer: None,
        })
        .await;
    }

    async fn tell(&self, event: AgentEvent) {
        // a closed channel means the run ended; ask's answer then fails as cancelled
        self.events.send(event).await.unwrap_or_default();
    }

    async fn accepted(&self, device: OwnedObjectPath, kind: RequestKind) -> Result<(), Refusal> {
        match self.ask(device, kind).await? {
            Answer::Accept => Ok(()),
            Answer::Reject | Answer::Passkey(_) | Answer::PinCode(_) => Err(rejected()),
        }
    }
}

/// Every method waits on its own task (zbus's default), so `Cancel` arrives while a question waits.
#[zbus::interface(name = "org.bluez.Agent1")]
impl Agent {
    async fn release(&self) {
        self.tell(AgentEvent::Release).await;
    }

    async fn request_pin_code(&self, device: OwnedObjectPath) -> Result<String, Refusal> {
        match self.ask(device, RequestKind::EnterPinCode).await? {
            Answer::PinCode(pin_code) if valid_pin_code(&pin_code) => Ok(pin_code),
            Answer::Accept | Answer::Reject | Answer::Passkey(_) | Answer::PinCode(_) => {
                Err(rejected())
            }
        }
    }

    async fn display_pin_code(&self, device: OwnedObjectPath, pincode: String) {
        self.show(device, RequestKind::DisplayPinCode { pin_code: pincode })
            .await;
    }

    async fn request_passkey(&self, device: OwnedObjectPath) -> Result<u32, Refusal> {
        match self.ask(device, RequestKind::EnterPasskey).await? {
            Answer::Passkey(passkey) if passkey <= PASSKEY => Ok(passkey),
            Answer::Accept | Answer::Reject | Answer::Passkey(_) | Answer::PinCode(_) => {
                Err(rejected())
            }
        }
    }

    async fn display_passkey(&self, device: OwnedObjectPath, passkey: u32, entered: u16) {
        self.show(device, RequestKind::DisplayPasskey { passkey, entered })
            .await;
    }

    async fn request_confirmation(
        &self,
        device: OwnedObjectPath,
        passkey: u32,
    ) -> Result<(), Refusal> {
        self.accepted(device, RequestKind::Confirm { passkey })
            .await
    }

    async fn request_authorization(&self, device: OwnedObjectPath) -> Result<(), Refusal> {
        self.accepted(device, RequestKind::Authorize).await
    }

    async fn authorize_service(
        &self,
        device: OwnedObjectPath,
        uuid: String,
    ) -> Result<(), Refusal> {
        self.accepted(device, RequestKind::AuthorizeService { uuid })
            .await
    }

    async fn cancel(&self) {
        self.tell(AgentEvent::Cancel).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> OwnedObjectPath {
        OwnedObjectPath::try_from("/org/bluez/hci0/dev_AA_00_00_00_00_01").unwrap()
    }

    /// What BlueZ gets back when the UI answers the question `ask` puts with `answer`; `None`
    /// drops the answer unsent.
    async fn asked<T>(
        ask: impl AsyncFnOnce(&Agent) -> Result<T, Refusal>,
        answer: Option<Answer>,
    ) -> Result<T, Refusal> {
        let (events, mut inbox) = mpsc::channel(4);
        let agent = Agent::new(events);
        let (result, ()) = tokio::join!(ask(&agent), async {
            let Some(AgentEvent::Request {
                answer: Some(sender),
                ..
            }) = inbox.recv().await
            else {
                panic!("no question came");
            };
            if let Some(answer) = answer {
                sender.send(answer).unwrap();
            }
        });
        result
    }

    #[tokio::test]
    async fn a_passkey_has_six_digits() {
        let passkey = |answer| asked(async |agent| agent.request_passkey(device()).await, answer);
        assert_eq!(
            passkey(Some(Answer::Passkey(999_999))).await.ok(),
            Some(999_999)
        );
        assert!(matches!(
            passkey(Some(Answer::Passkey(1_000_000))).await,
            Err(Refusal::Rejected(_))
        ));
        assert!(matches!(
            passkey(Some(Answer::Accept)).await,
            Err(Refusal::Rejected(_))
        ));
    }

    #[tokio::test]
    async fn a_pin_code_is_one_to_sixteen_ascii_characters() {
        let pin = |code: &str| {
            asked(
                async |agent| agent.request_pin_code(device()).await,
                Some(Answer::PinCode(code.into())),
            )
        };
        assert_eq!(pin("0000").await.ok().as_deref(), Some("0000"));
        assert_eq!(
            pin(&"9".repeat(16)).await.ok().map(|code| code.len()),
            Some(16)
        );
        for invalid in ["", "12345678901234567", "häj"] {
            assert!(
                matches!(pin(invalid).await, Err(Refusal::Rejected(_))),
                "{invalid:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_question_that_loses_its_answer_ends_as_cancelled() {
        let confirmed = asked(
            async |agent| agent.request_confirmation(device(), 7).await,
            None,
        )
        .await;
        assert!(matches!(confirmed, Err(Refusal::Canceled(_))));
        let accepted = asked(
            async |agent| agent.request_authorization(device()).await,
            Some(Answer::Accept),
        )
        .await;
        assert!(accepted.is_ok());
    }
}
