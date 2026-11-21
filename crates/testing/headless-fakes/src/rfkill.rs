//! A fake rfkill device with one Bluetooth radio, standing in for `/dev/rfkill`: the Bluetooth
//! service reads and lifts blocks on the Unix socket `$ATRIA_TEST_RFKILL` names (the session
//! exports `<session>/runtime/rfkill`), never the machine's device. Whoever connects gets the
//! radio's `ADD` event, then a `CHANGE` per change, and a `CHANGE_ALL` or `CHANGE` written back
//! sets the soft block, as `rfkill unblock bluetooth` does.
//!
//! `headless-fakes rfkill COMMAND`:
//!
//! - `block` and `unblock` set the radio's soft block, as `rfkill block bluetooth` does;
//! - `status` prints `blocked` or `unblocked`.
//!
//! The 8-byte event is `struct rfkill_event` of the kernel's `rfkill.h`; `atria-bluetooth`'s
//! `rfkill.rs` has the same encoding for its side, and its tests run against this fake.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;

use crate::Error;
use crate::control::{self, Fake, Plain, Registry};
use crate::faults::{Record, Tape};

const EVENT_SIZE: usize = 8;
const TYPE_BLUETOOTH: u8 = 2;
const OP_ADD: u8 = 0;
const OP_CHANGE: u8 = 2;
const OP_CHANGE_ALL: u8 = 3;
/// The index of the one radio.
const RADIO: u32 = 0;

const USAGE: &str = "usage: rfkill block | unblock | status";

/// The `[rfkill]` section: it has no keys, its presence starts the fake.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scenario {}

/// A fake rfkill device, until the runtime that started it ends.
#[derive(Debug, Clone)]
pub struct Rfkill {
    soft: Arc<watch::Sender<bool>>,
    /// The writes the readers made, and the faults set on them.
    tape: Arc<Tape>,
}

impl Rfkill {
    /// Listens on the Unix socket at `path`, on the runtime this is called in, with the radio
    /// unblocked.
    ///
    /// # Errors
    ///
    /// When the socket can't be bound.
    pub fn start(path: &Path) -> Result<Self, Error> {
        let listener = control::bind(path)?;
        let soft = Arc::new(watch::channel(false).0);
        let tape = Arc::new(Tape::default());
        tokio::spawn(accept(listener, Arc::clone(&soft), Arc::clone(&tape)));
        Ok(Self { soft, tape })
    }

    /// Sets the radio's soft block and tells every reader when it changed.
    pub fn set_soft_blocked(&self, blocked: bool) {
        self.soft
            .send_if_modified(|soft| std::mem::replace(soft, blocked) != blocked);
    }

    /// Whether the radio is soft blocked.
    pub fn soft_blocked(&self) -> bool {
        *self.soft.borrow()
    }
}

/// Starts the session's rfkill. A write of a reader is recorded as `CHANGE` or `CHANGE_ALL`
/// with `{"idx", "type", "soft"}`; a `delay` holds it back before it acts, and a `fail` drops it
/// (the radio keeps its state and no event comes), where the device would fail the write.
pub(crate) fn start(session: &Path, registry: &Registry) -> Result<(), Error> {
    let rfkill = Rfkill::start(&data_socket(session))?;
    let reset = rfkill.clone();
    let part = Plain::new("rfkill", Arc::clone(&rfkill.tape), move || {
        reset.set_soft_blocked(false);
        std::future::ready(())
    });
    registry.register(Fake::new("rfkill", vec![part]).with_sync(move |op, args| {
        if args.is_empty() {
            command(&rfkill, op)
        } else {
            Err(USAGE.to_owned())
        }
    }));
    Ok(())
}

fn data_socket(session: &Path) -> PathBuf {
    session.join("runtime/rfkill")
}

fn command(rfkill: &Rfkill, line: &str) -> Result<String, String> {
    match line {
        "block" | "unblock" => {
            rfkill.set_soft_blocked(line == "block");
            Ok(String::new())
        }
        "status" => Ok(if rfkill.soft_blocked() {
            "blocked\n".to_owned()
        } else {
            "unblocked\n".to_owned()
        }),
        _ => Err(String::new()),
    }
}

/// One event of the radio: `idx`, `type`, `op`, `soft`, `hard` in the host's byte order.
fn event(op: u8, soft: bool) -> [u8; EVENT_SIZE] {
    let [a, b, c, d] = RADIO.to_ne_bytes();
    [a, b, c, d, TYPE_BLUETOOTH, op, u8::from(soft), 0]
}

async fn accept(listener: UnixListener, soft: Arc<watch::Sender<bool>>, tape: Arc<Tape>) {
    while let Ok((stream, _)) = listener.accept().await {
        tokio::spawn(reader(stream, Arc::clone(&soft), Arc::clone(&tape)));
    }
}

/// Serves one connection: the radio's state to it, and what it writes into the state.
async fn reader(stream: UnixStream, soft: Arc<watch::Sender<bool>>, tape: Arc<Tape>) {
    let (mut requests, mut events) = stream.into_split();
    let mut radio = soft.subscribe();
    let now = *radio.borrow_and_update();
    if events.write_all(&event(OP_ADD, now)).await.is_err() {
        return;
    }
    let mut written = tokio::spawn(async move {
        let mut bytes = [0; EVENT_SIZE];
        while requests.read_exact(&mut bytes).await.is_ok() {
            let [a, b, c, d, kind, op, block, _hard] = bytes;
            let index = u32::from_ne_bytes([a, b, c, d]);
            let asked = match op {
                OP_CHANGE_ALL => true,
                OP_CHANGE => index == RADIO,
                _ => false,
            };
            if asked && kind == TYPE_BLUETOOTH {
                let blocked = block != 0;
                let member = if op == OP_CHANGE_ALL {
                    "CHANGE_ALL"
                } else {
                    "CHANGE"
                };
                tape.record(Record::request(
                    member,
                    json!({"idx": index, "type": kind, "soft": blocked}),
                ));
                let hit = tape.hit(member, None);
                if !hit.delay.is_zero() {
                    tokio::time::sleep(hit.delay).await;
                }
                if hit.fail.is_none() {
                    soft.send_if_modified(|soft| std::mem::replace(soft, blocked) != blocked);
                }
            }
        }
    });
    loop {
        tokio::select! {
            changed = radio.changed() => {
                if changed.is_err() {
                    break;
                }
                let now = *radio.borrow_and_update();
                if events.write_all(&event(OP_CHANGE, now)).await.is_err() {
                    break;
                }
            }
            _ = &mut written => break,
        }
    }
    written.abort();
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;
    use crate::faults::{Action, Fault, Times};

    async fn next(stream: &mut UnixStream) -> [u8; EVENT_SIZE] {
        let mut bytes = [0; EVENT_SIZE];
        timeout(Duration::from_secs(5), stream.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        bytes
    }

    #[tokio::test]
    async fn a_reader_gets_the_radio_then_every_change_and_can_lift_the_block() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rfkill");
        let rfkill = Rfkill::start(&path).unwrap();
        let mut stream = UnixStream::connect(&path).await.unwrap();
        assert_eq!(next(&mut stream).await, event(OP_ADD, false));

        assert_eq!(command(&rfkill, "block"), Ok(String::new()));
        assert_eq!(next(&mut stream).await, event(OP_CHANGE, true));
        assert_eq!(command(&rfkill, "status"), Ok("blocked\n".to_owned()));

        // what `rfkill unblock bluetooth` writes
        stream
            .write_all(&event(OP_CHANGE_ALL, false))
            .await
            .unwrap();
        assert_eq!(next(&mut stream).await, event(OP_CHANGE, false));
        assert!(!rfkill.soft_blocked());

        // a reader that comes later gets the state as it is
        rfkill.set_soft_blocked(true);
        let mut later = UnixStream::connect(&path).await.unwrap();
        assert_eq!(next(&mut later).await, event(OP_ADD, true));
        assert!(command(&rfkill, "toggle").is_err());
    }

    #[tokio::test]
    async fn the_writes_of_a_reader_are_recorded_and_a_fail_drops_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rfkill");
        let rfkill = Rfkill::start(&path).unwrap();
        let mut stream = UnixStream::connect(&path).await.unwrap();
        assert_eq!(next(&mut stream).await, event(OP_ADD, false));

        stream.write_all(&event(OP_CHANGE_ALL, true)).await.unwrap();
        assert_eq!(next(&mut stream).await, event(OP_CHANGE, true));
        let calls = rfkill.tape.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].member, "CHANGE_ALL");
        assert_eq!(calls[0].args["soft"], true);

        rfkill.tape.add(Fault {
            member: "CHANGE_ALL".to_owned(),
            property: None,
            action: Action::Fail {
                error: String::new(),
                message: String::new(),
            },
            times: Times::Count(1),
        });
        stream
            .write_all(&event(OP_CHANGE_ALL, false))
            .await
            .unwrap();
        // the dropped write is followed by one that goes through
        stream
            .write_all(&event(OP_CHANGE_ALL, false))
            .await
            .unwrap();
        assert_eq!(next(&mut stream).await, event(OP_CHANGE, false));
        assert_eq!(rfkill.tape.calls().len(), 3);
    }
}
