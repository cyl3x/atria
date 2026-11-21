//! The fakes as a test sees them: on a private bus with the default scenario, asked through the
//! control protocol and called by a client of the bus.

use std::sync::Arc;
use std::time::{Duration, Instant};

use atria_test_support::PrivateBus;
use serde_json::{Value, json};
use tempfile::TempDir;
use zbus::fdo::DBusProxy;
use zbus::names::BusName;
use zbus::{Connection, Message};

use crate::control::Registry;
use crate::{load, start_on};

const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const DEVICE: &str = "org.freedesktop.UPower.Device";
const DISPLAY: &str = "/org/freedesktop/UPower/devices/DisplayDevice";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const BROKEN: &str = "org.example.Broken";

struct Rig {
    _bus: PrivateBus,
    _session: TempDir,
    registry: Arc<Registry>,
    client: Connection,
}

impl Rig {
    async fn start() -> Self {
        let bus = PrivateBus::start();
        let session = tempfile::tempdir().unwrap();
        std::fs::create_dir(session.path().join("runtime")).unwrap();
        let registry = Arc::new(Registry::default());
        let address = bus.address.clone();
        start_on(
            load(None).unwrap(),
            session.path(),
            [&address, &address],
            &registry,
        )
        .await
        .unwrap();
        let client = zbus::connection::Builder::address(address.as_str())
            .build()
            .await
            .unwrap();
        Self {
            _bus: bus,
            _session: session,
            registry,
            client,
        }
    }

    /// The reply to a control request.
    async fn ask(&self, request: Value) -> Value {
        serde_json::from_str(&self.registry.answer(&request.to_string()).await).unwrap()
    }

    async fn ok(&self, request: Value) -> Value {
        let reply = self.ask(request).await;
        assert!(reply.get("error").is_none(), "{reply}");
        reply["ok"].clone()
    }

    async fn calls(&self, fake: &str) -> Vec<Value> {
        let calls = self.ok(json!({"fake": fake, "op": "calls"})).await;
        calls.as_array().cloned().unwrap_or_default()
    }

    async fn call(
        &self,
        name: &str,
        path: &str,
        interface: &str,
        member: &str,
    ) -> zbus::Result<Message> {
        self.client
            .call_method(Some(name), path, Some(interface), member, &())
            .await
    }

    async fn percentage(&self) -> zbus::Result<f64> {
        let reply = self
            .client
            .call_method(
                Some(UPOWER),
                DISPLAY,
                Some(PROPERTIES),
                "Get",
                &(DEVICE, "Percentage"),
            )
            .await?;
        let body = reply.body();
        let value: zbus::Variant<'_> = body.deserialize()?;
        Ok(f64::try_from(value).unwrap())
    }

    async fn has_owner(&self, name: &str) -> bool {
        let name = BusName::try_from(name).unwrap();
        DBusProxy::new(&self.client)
            .await
            .unwrap()
            .name_has_owner(name)
            .await
            .unwrap()
    }
}

fn broken(result: &zbus::Result<Message>) -> Option<(String, String)> {
    match result {
        Err(zbus::Error::MethodError(name, message, _)) => {
            Some((name.to_string(), message.clone().unwrap_or_default()))
        }
        _ => None,
    }
}

#[tokio::test]
async fn the_calls_are_logged_in_order_with_their_arguments_as_json() {
    let rig = Rig::start().await;
    rig.call(UPOWER, UPOWER_PATH, UPOWER, "GetCriticalAction")
        .await
        .unwrap();
    rig.call(UPOWER, UPOWER_PATH, UPOWER, "EnumerateDevices")
        .await
        .unwrap();
    rig.percentage().await.unwrap();
    rig.call(
        UPOWER,
        UPOWER_PATH,
        "org.freedesktop.DBus.Introspectable",
        "Introspect",
    )
    .await
    .unwrap();

    let calls = rig.calls("upower").await;
    let members: Vec<&str> = calls
        .iter()
        .filter_map(|call| call["member"].as_str())
        .collect();
    assert_eq!(
        members,
        ["GetCriticalAction", "EnumerateDevices", "Get"],
        "no Introspect"
    );
    let get = &calls[2];
    assert_eq!(get["args"], json!([DEVICE, "Percentage"]));
    assert_eq!(get["path"], DISPLAY);
    assert_eq!(get["interface"], PROPERTIES);
    assert_eq!(
        get["sender"].as_str(),
        rig.client.unique_name().map(|name| name.as_str())
    );
    let numbers: Vec<u64> = calls
        .iter()
        .filter_map(|call| call["seq"].as_u64())
        .collect();
    assert!(
        numbers.windows(2).all(|pair| pair[0] < pair[1]),
        "{numbers:?}"
    );

    // another fake's calls are its own
    assert_eq!(rig.calls("logind").await.len(), 0);
    rig.ok(json!({"fake": "upower", "op": "clear_calls"})).await;
    assert_eq!(rig.calls("upower").await.len(), 0);
}

#[tokio::test]
async fn a_fail_answers_with_its_error_the_times_it_has() {
    let rig = Rig::start().await;
    let critical = || rig.call(UPOWER, UPOWER_PATH, UPOWER, "GetCriticalAction");
    let fail = |times: Value| {
        json!({"fake": "upower", "op": "fail", "member": "GetCriticalAction", "error": BROKEN,
               "message": "no way", "times": times})
    };

    rig.ok(fail(json!("once"))).await;
    assert_eq!(
        broken(&critical().await),
        Some((BROKEN.to_owned(), "no way".to_owned()))
    );
    critical().await.unwrap();

    rig.ok(fail(json!(2))).await;
    assert!(broken(&critical().await).is_some());
    assert!(broken(&critical().await).is_some());
    critical().await.unwrap();

    rig.ok(fail(json!("always"))).await;
    for _ in 0..5 {
        assert!(broken(&critical().await).is_some());
    }
    rig.ok(json!({"fake": "upower", "op": "clear_faults"}))
        .await;
    critical().await.unwrap();
    // a failed call is in the log, as the shell made it
    assert!(rig.calls("upower").await.len() >= 9);
}

#[tokio::test]
async fn a_fail_on_a_property_names_it_and_leaves_the_others() {
    let rig = Rig::start().await;
    rig.ok(
        json!({"fake": "upower", "op": "fail", "member": "Get", "property": "Percentage",
                  "error": BROKEN, "times": "always"}),
    )
    .await;
    assert!(matches!(
        rig.percentage().await,
        Err(zbus::Error::MethodError(..))
    ));
    rig.call(UPOWER, UPOWER_PATH, UPOWER, "GetCriticalAction")
        .await
        .unwrap();
    let on_battery = rig
        .client
        .call_method(
            Some(UPOWER),
            UPOWER_PATH,
            Some(PROPERTIES),
            "Get",
            &(UPOWER, "OnBattery"),
        )
        .await;
    assert!(on_battery.is_ok(), "another property reads");
}

#[tokio::test]
async fn a_delay_holds_one_reply_and_blocks_no_other_call() {
    let rig = Rig::start().await;
    rig.ok(json!({"fake": "upower", "op": "delay", "member": "GetCriticalAction", "ms": 300}))
        .await;
    let started = Instant::now();
    let slow = rig.call(UPOWER, UPOWER_PATH, UPOWER, "GetCriticalAction");
    let quick = async {
        rig.call(UPOWER, UPOWER_PATH, UPOWER, "EnumerateDevices")
            .await
            .unwrap();
        started.elapsed()
    };
    let (slow, quick) = tokio::join!(slow, quick);
    slow.unwrap();
    assert!(
        quick < Duration::from_millis(250),
        "another call waited {quick:?}"
    );
    assert!(started.elapsed() >= Duration::from_millis(300));

    // once is used up
    let again = Instant::now();
    rig.call(UPOWER, UPOWER_PATH, UPOWER, "GetCriticalAction")
        .await
        .unwrap();
    assert!(again.elapsed() < Duration::from_millis(250));

    // a delay and a fail together: the call waits, then fails
    rig.ok(json!({"fake": "upower", "op": "delay", "member": "GetCriticalAction", "ms": 100}))
        .await;
    rig.ok(json!({"fake": "upower", "op": "fail", "member": "GetCriticalAction", "error": BROKEN}))
        .await;
    let both = Instant::now();
    let result = rig
        .call(UPOWER, UPOWER_PATH, UPOWER, "GetCriticalAction")
        .await;
    assert!(broken(&result).is_some());
    assert!(both.elapsed() >= Duration::from_millis(100));
}

#[tokio::test]
async fn a_daemon_vanishes_and_comes_back_with_its_state() {
    let rig = Rig::start().await;
    rig.ok(json!({"fake": "upower", "op": "set", "args": ["33", "charging"]}))
        .await;
    assert!(rig.has_owner(UPOWER).await);
    assert!((rig.percentage().await.unwrap() - 33.0).abs() < 0.01);

    let unique = DBusProxy::new(&rig.client)
        .await
        .unwrap()
        .get_name_owner(BusName::try_from(UPOWER).unwrap())
        .await
        .unwrap();
    rig.ok(json!({"fake": "upower", "op": "vanish"})).await;
    assert!(!rig.has_owner(UPOWER).await);
    // a call to the connection that is still there fails at once, as for a daemon that went
    let held = rig
        .call(unique.as_str(), UPOWER_PATH, UPOWER, "GetCriticalAction")
        .await;
    assert!(
        matches!(&held, Err(zbus::Error::FDO(error)) if matches!(**error, zbus::fdo::Error::ServiceUnknown(_))),
        "{held:?}"
    );
    assert!(rig.percentage().await.is_err(), "nobody answers");
    // the other daemons stay
    assert!(rig.has_owner("org.freedesktop.login1").await);

    rig.ok(json!({"fake": "upower", "op": "back"})).await;
    assert!(rig.has_owner(UPOWER).await);
    assert!(
        (rig.percentage().await.unwrap() - 33.0).abs() < 0.01,
        "the state is the one it left with"
    );
    // back without a vanish is no harm
    rig.ok(json!({"fake": "upower", "op": "back"})).await;
}

#[tokio::test]
async fn reset_all_puts_the_state_the_log_the_faults_and_the_names_back() {
    let rig = Rig::start().await;
    let before = rig.percentage().await.unwrap();
    rig.ok(json!({"fake": "upower", "op": "set", "args": ["7", "discharging"]}))
        .await;
    rig.ok(
        json!({"fake": "upower", "op": "fail", "member": "GetCriticalAction", "error": BROKEN,
                  "times": "always"}),
    )
    .await;
    rig.ok(json!({"fake": "upower", "op": "vanish"})).await;
    rig.ok(
        json!({"fake": "logind", "op": "delay", "member": "CanSuspend", "ms": 5000,
                  "times": "always"}),
    )
    .await;
    rig.ok(json!({"fake": "rfkill", "op": "block"})).await;
    rig.ok(
        json!({"fake": "network", "op": "fail", "member": "ActivateConnection", "error": BROKEN}),
    )
    .await;

    let started = Instant::now();
    rig.ok(json!({"fake": "all", "op": "reset"})).await;
    let took = started.elapsed();
    eprintln!("reset all took {took:?}");
    // the reset doesn't wait out the 5 s delay it cancels; a tighter bound fails on a loaded machine
    assert!(
        took < Duration::from_millis(2500),
        "reset all took {took:?}"
    );

    assert!(rig.has_owner(UPOWER).await);
    assert!((rig.percentage().await.unwrap() - before).abs() < 0.01);
    rig.call(UPOWER, UPOWER_PATH, UPOWER, "GetCriticalAction")
        .await
        .unwrap();
    let started = Instant::now();
    rig.call(
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        "CanSuspend",
    )
    .await
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the delay is gone"
    );
    assert_eq!(
        rig.ok(json!({"fake": "rfkill", "op": "status"})).await,
        "unblocked\n"
    );
    // the log holds only what came after the reset
    let calls = rig.calls("upower").await;
    assert!(
        calls.iter().all(|call| call["member"] != "Set"),
        "{calls:?}"
    );
    assert_eq!(calls.len(), 2, "the Get and the call above: {calls:?}");
}

#[tokio::test]
async fn the_protocol_refuses_what_it_cannot_do_with_a_message() {
    let rig = Rig::start().await;
    let refused = |reply: &Value| reply["error"].as_str().unwrap_or_default().to_owned();
    let reply = rig.ask(json!({"fake": "nope", "op": "calls"})).await;
    assert!(
        refused(&reply).starts_with("no fake nope; running: "),
        "{reply}"
    );
    assert!(refused(&reply).contains("upower"));
    let reply = rig.ask(json!({"fake": "upower", "op": "dance"})).await;
    assert!(
        refused(&reply).contains("upower has no op `dance`"),
        "{reply}"
    );
    let reply = rig
        .ask(json!({"fake": "upower", "op": "set", "args": ["101", "charging"]}))
        .await;
    assert!(refused(&reply).contains("not a percentage"), "{reply}");
    let reply = rig.ask(json!({"fake": "rfkill", "op": "vanish"})).await;
    assert!(refused(&reply).contains("has no bus name"), "{reply}");
    let reply = rig
        .ask(json!({"fake": "upower", "op": "delay", "member": "X", "ms": "soon"}))
        .await;
    assert!(refused(&reply).contains("`ms`"), "{reply}");
    let reply = rig
        .ask(json!({"fake": "upower", "op": "fail", "member": "X", "error": BROKEN, "times": -1}))
        .await;
    assert!(refused(&reply).contains("times"), "{reply}");
    let text = rig.registry.answer("{").await;
    assert!(text.contains("not JSON"), "{text}");
}

/// The fakes that are on a bus, with the names the protocol knows them by.
const BUS_FAKES: [&str; 8] = [
    "network",
    "bluetooth",
    "upower",
    "power-profiles",
    "media",
    "tray",
    "logind",
    "polkit",
];

#[tokio::test]
async fn a_fail_reaches_every_member_each_bus_fake_handles() {
    let rig = Rig::start().await;
    let mut members = 0;
    for fake in BUS_FAKES {
        let parts = rig.registry.parts(fake);
        assert!(!parts.is_empty(), "{fake} runs in the default scenario");
        for part in parts {
            let handled = part.handled();
            assert!(handled.len() >= 3, "{fake} lists its members: {handled:?}");
            for (name, path, interface, member) in handled {
                rig.ok(
                    json!({"fake": fake, "op": "fail", "member": member, "error": BROKEN,
                              "times": "always"}),
                )
                .await;
                let result = rig.call(&name, &path, &interface, &member).await;
                let (error, _) = broken(&result)
                    .unwrap_or_else(|| panic!("{fake} {interface}.{member} at {path}: {result:?}"));
                assert_eq!(error, BROKEN, "{fake} {interface}.{member}");
                rig.ok(json!({"fake": fake, "op": "clear_faults"})).await;
                members += 1;
            }
        }
    }
    assert!(members > 40, "{members} members tried");
}
