//! The sample service (`sample/service.rs`), which uses every part of a definition, tested
//! through its definition and as an actor. Its generated files are committed in `tests/ui/`.

use std::assert_matches;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use atria_core::actor::{ActionType, Ctx, Demand, Failure, Needs, Service as _, Snapshot};
use atria_core::definition::{
    Activity, Answer, AnyQuery, ArgumentError, AttemptKey, Callable, Callback, Color, Contexts,
    Definition, Demanded, GeneratedError, GlobalDef, KeyboardModifiers, Length, ListDef,
    MouseCursor, PointerEventButton, PointerEventKind, Query, Service, Shape, Shown, TargetValue,
    Value, Wants, check_generated,
};
use atria_core::runtime::{Attempts, Began, Local, Tables};
use tokio::task::LocalSet;

#[path = "sample/service.rs"]
mod service;

use service::*;

fn global() -> Option<GlobalDef> {
    Sample::definition().globals.into_iter().next()
}

#[test]
fn the_generated_file_is_the_committed_one() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui");
    check_generated(&Sample::definition(), &dir).unwrap_or_else(|error| panic!("{error}"));
}

#[test]
fn a_member_name_a_global_declares_twice_is_refused() {
    let twice = Definition::new("twice").global(
        GlobalDef::new::<LevelsView, SampleState>()
            .action::<RetryAttempt>()
            .action::<RetryAttempt>(),
    );
    let error = Tables::new([&twice]).err().map(|error| error.to_string());
    assert_eq!(
        error.as_deref(),
        Some("`Levels` declares `retry-attempt` twice")
    );
}

#[test]
fn an_action_a_surface_gave_two_handlers_is_refused() {
    let mut twice = Definition::new("twice");
    twice.twice = vec!["Ping"];
    let error = Tables::new([&twice]).err().map(|error| error.to_string());
    assert_eq!(error.as_deref(), Some("`twice` declares `Ping` twice"));
}

#[test]
fn a_missing_generated_file_is_out_of_date() {
    let dir = tempfile::tempdir().unwrap();
    let error = check_generated(&Sample::definition(), dir.path()).unwrap_err();
    assert_matches!(error, GeneratedError::OutOfDate { .. });
    assert!(error.to_string().contains("out of date"), "{error}");
}

#[test]
fn only_a_view_that_says_so_has_a_focused_output() {
    let definition = Sample::definition();
    let mut state = SampleState::default();
    assert_eq!(definition.globals[0].focused_output(&state), None);
    assert_eq!(definition.globals[1].focused_output(&state), None);
    state.items.push(Item {
        name: "DP-1".into(),
        level: Level::Loud,
        ..Item::default()
    });
    assert_eq!(
        definition.globals[0].focused_output(&state),
        Some("DP-1".to_owned())
    );
    assert_eq!(definition.globals[1].focused_output(&state), None);
}

#[test]
fn the_definition_has_every_member_in_order() {
    let global = global().unwrap();
    let names: Vec<&str> = global
        .properties
        .iter()
        .map(|property| property.name)
        .collect();
    assert_eq!(
        names,
        [
            "available",
            "availability",
            "has-load",
            "load",
            "items",
            "loud",
            "level",
            "badge",
            "ink",
            "cursor"
        ]
    );
    assert_eq!(global.availability_properties(), Some((0, 1)));
    assert_eq!(global.properties[1].slint_type, "ServiceAvailability");
    assert_eq!(
        SampleView::LOAD,
        atria_core::definition::PropertyId::new("Sample", 3)
    );
    assert_eq!(SampleView::LOUD.index, 5);
    assert_eq!(global.properties[4].list, Some(ListDef::Keyed("id")));
    assert_eq!(global.properties[5].list, Some(ListDef::Items));
    assert!(global.properties[4].long);
    let actions: Vec<&str> = global.actions.iter().map(|action| action.name).collect();
    assert_eq!(
        actions,
        ["set-level", "louden", "rescan", "open", "poke", "mark"]
    );
    assert!(global.actions[3].activates);
    assert!(global.actions[4].window_point && !global.actions[3].window_point);
    // `louden` reports through `set-level`'s attempt, by the same target
    let louden = &global.actions[1];
    assert!(louden.attempt.is_none());
    assert_eq!(
        louden.feeds.map(|feed| (feed.action, feed.target)),
        Some(("set-level", &[0][..]))
    );
    assert_eq!(global.rates[0].name, "load-every");
    assert_eq!(global.rates[0].returns, "SampleLoad");
    assert_eq!(global.queries[0].attempt, Some("lookup-attempt"));
    assert_eq!(global.activities[0].callback, "activity-sample-hold");
    assert!(global.activities[1].logic_only);
    assert_eq!(global.events[0].callback, "sample-level-changed");
    assert_eq!(global.file(), "sample.slint");
    assert_eq!(
        global.exports(),
        [
            "SampleLoad",
            "SampleLevel",
            "SampleItem",
            "SampleFailureReason",
            "SampleFailure",
            "SampleAttempt",
            "Sample",
            "SampleHold",
            "SampleServer"
        ]
    );
    assert_matches!(global.callable("open"), Some(Callable::Action(_)));
    assert_matches!(global.callable("load-every"), Some(Callable::Rate(_)));
    assert_matches!(global.callable("lookup"), Some(Callable::Query(_)));
    assert_matches!(global.callable("level-name"), Some(Callable::Function(_)));
    assert_matches!(
        global.callable("lookup-attempt"),
        Some(Callable::QueryAttempt(_))
    );
    assert_matches!(
        global.callable("activity-sample-server"),
        Some(Callable::Activity(_))
    );
    assert!(
        global.callable("items").is_none(),
        "a property isn't called"
    );
    assert_eq!(Sample::NAME, "sample");
}

#[test]
fn values_round_trip() {
    let item = Item {
        charge: Some(0.5),
        level: Level::PowerOff,
        ..item("a", "Alpha")
    };
    let value = item.to_value();
    assert_eq!(value.field("has-charge"), Some(&Value::Bool(true)));
    assert_eq!(
        value.field("level"),
        Some(&Value::variant("SampleLevel", "power-off"))
    );
    assert_eq!(Item::from_value(&value), Some(item.clone()));
    let uncharged = Item {
        charge: None,
        ..item
    };
    let value = uncharged.to_value();
    assert_eq!(
        value.field("charge"),
        Some(&Value::Number(0.0)),
        "the default"
    );
    assert_eq!(Item::from_value(&value), Some(uncharged));
    assert_eq!(Level::from_value(&Value::variant("Other", "loud")), None);
    assert_eq!(
        Level::from_value(&Value::variant("SampleLevel", "shout")),
        None
    );
    assert_eq!(Item::slint_field("id"), Some("id"));
    assert_eq!(Item::slint_field("nothing"), None);

    let set = SetLevel {
        id: "b".into(),
        level: Level::Loud,
    };
    let back = SetLevel::parse(&set.to_values(), None).unwrap();
    assert_eq!((back.id.as_str(), back.level), ("b", Level::Loud));
    let open = Open::parse(&[Value::from("a")], Some("token".into())).unwrap();
    assert_eq!(open.token.as_deref(), Some("token"));
    assert_eq!(
        Open {
            id: "a".into(),
            token: None,
        }
        .to_values(),
        [Value::from("a")],
        "the token isn't an argument"
    );
    let lookup = Lookup { text: "lp".into() };
    assert_eq!(Lookup::parse(&lookup.to_values(), 1.0), Ok(lookup));
    let hold = SampleHold {
        linger: Duration::from_millis(300),
        items: vec!["a".into()],
        loud: true,
        limit: 3,
    };
    assert_eq!(SampleHold::parse(&hold.to_values()), Ok(hold));
    assert_eq!(SampleServer::parse(&[]), Ok(SampleServer));
}

#[test]
fn a_setter_replaces_by_its_target_and_a_command_does_not_wait() {
    use atria_core::actor::ActionKind;
    let set = |id: &str| SetLevel {
        id: id.into(),
        level: Level::Loud,
    };
    assert!(set("a").replaces(&set("a")));
    assert!(!set("a").replaces(&set("b")));
    assert!(!Rescan.replaces(&Rescan));
    assert_eq!(SetLevel::KIND, ActionKind::Setter);
    const { assert!(SetLevel::WAITS) };
    assert_eq!(Open::KIND, ActionKind::Command { repeat: false });
    // a command waits for an unavailable service too, within its bound
    const { assert!(Open::WAITS) };
    const { assert!(Rescan::WAITS) };
}

#[test]
fn a_publish_sets_only_the_properties_that_changed() {
    let global = global().unwrap();
    let mut shown = Shown::default();
    // what a publish sets, by index, with the values
    let mut publish = |state: Option<&SampleState>| {
        let mut set = Vec::new();
        let state = state.map(|state| state as &dyn std::any::Any);
        global.show(state, &mut shown, &mut |index, value| {
            set.push((index, value));
        });
        set
    };
    let indices = |set: &[(usize, Value)]| set.iter().map(|(index, _)| *index).collect::<Vec<_>>();
    let mut state = SampleState {
        load: None,
        items: vec![item("a", "Alpha")],
        level: Level::Quiet,
        badge: None,
        ..SampleState::default()
    };
    let first = publish(Some(&state));
    assert_eq!(
        indices(&first),
        [2, 3, 4, 5, 6, 7, 8, 9],
        "every view property the first time"
    );

    state.level = Level::Loud;
    assert_eq!(
        publish(Some(&state)),
        [(6, Value::variant("SampleLevel", "loud"))]
    );

    state.load = Some(Load {
        total: 0.5,
        cores: Vec::new(),
    });
    assert_eq!(indices(&publish(Some(&state))), [2, 3], "has-load and load");

    state.load = Some(Load {
        total: 0.75,
        cores: Vec::new(),
    });
    assert_eq!(indices(&publish(Some(&state))), [3], "has-load stays");
    assert_eq!(publish(Some(&state)), [], "nothing changed");
    assert_eq!(
        indices(&publish(None)),
        [2, 3, 4, 6],
        "back to the defaults; `loud` was empty already"
    );
}

#[test]
fn parsers_refuse_wrong_arity_and_types_with_a_message() {
    let global = global().unwrap();
    let set_level = &global.actions[0];
    let message = |result: Result<atria_core::runtime::BoxedAction, ArgumentError>| {
        result.err().map(|error| error.to_string())
    };
    assert_eq!(
        message(set_level.parse(&[Value::from("a")], None)).as_deref(),
        Some("`set-level` takes 2 arguments, not 1")
    );
    assert_eq!(
        message(set_level.parse(&[Value::from("a"), Value::from("loud")], None)).as_deref(),
        Some("`set-level` argument 2 (`level`) is a string, not a valid `SampleLevel`")
    );
    assert!(
        set_level
            .parse(
                &[Value::from("a"), Value::variant("SampleLevel", "loud")],
                None
            )
            .is_ok()
    );
    assert_eq!(
        message(global.actions[2].parse(&[Value::Bool(true)], None)).as_deref(),
        Some("`rescan` takes 0 arguments, not 1")
    );
    assert_eq!(
        global.queries[0]
            .parse(&[Value::Number(1.0)], 1.0)
            .err()
            .map(|error| error.to_string())
            .as_deref(),
        Some("`lookup` argument 1 (`text`) is a number, not a valid `string`")
    );
    assert_eq!(
        global.rates[0]
            .interval(&[])
            .err()
            .map(|error| error.to_string())
            .as_deref(),
        Some("`load-every` takes 1 argument, not 0")
    );
    assert_eq!(global.queries[0].pending_value(), Value::List(Vec::new()));
}

#[test]
fn the_demand_joins_reads_asks_and_activities() {
    let definition = Sample::definition();
    let mut demanded = Demanded::default();
    demanded.read(SampleView::LOAD);
    demanded.read(SampleView::LOUD);
    let call = |demanded: &mut Demanded, callback, arguments| {
        demanded.call("Sample", callback, arguments, 1.0);
    };
    call(&mut demanded, "load-every", vec![Value::Number(1000.0)]);
    call(&mut demanded, "load-every", vec![Value::Number(0.0)]);
    call(&mut demanded, "load-every", vec![Value::from("fast")]);
    call(&mut demanded, "lookup", vec![Value::from("lp")]);
    call(&mut demanded, "lookup-attempt", vec![Value::from("lp")]);
    call(&mut demanded, "lookup", vec![Value::from("et")]);
    let hold = |linger: f64, item: &str, loud: bool, limit: f64| {
        vec![
            Value::Number(linger),
            Value::List(vec![Value::from(item)]),
            Value::Bool(loud),
            Value::Number(limit),
        ]
    };
    call(
        &mut demanded,
        "activity-sample-hold",
        hold(300.0, "a", false, 50.0),
    );
    call(
        &mut demanded,
        "activity-sample-hold",
        hold(900.0, "b", true, 10.0),
    );
    call(
        &mut demanded,
        "activity-sample-hold",
        vec![Value::Bool(true)],
    );
    demanded.call("Other", "lookup", vec![Value::from("not ours")], 1.0);

    let mut refused = Vec::new();
    let demand = definition.demand(&demanded, &mut |error| refused.push(error.to_string()));
    assert_eq!(demand.rate(SampleView::LOAD), Some(Duration::from_secs(1)));
    assert!(demand.reads(SampleView::LOUD));
    assert_eq!(
        demand.rate(SampleView::LOUD),
        None,
        "watched, not rate-driven"
    );
    let asked: Vec<&str> = demand
        .queries::<Lookup>()
        .map(|lookup| lookup.text.as_str())
        .collect();
    assert_eq!(asked, ["lp", "et"], "each once, its attempt the same ask");
    assert_eq!(
        demand.placed::<SampleHold>(),
        Some(&SampleHold {
            linger: Duration::from_millis(900),
            items: vec!["a".into(), "b".into()],
            loud: true,
            limit: 10,
        })
    );
    assert_eq!(demand.placed::<SampleServer>(), None);
    assert_eq!(
        refused,
        [
            "`load-every` argument 1 (`interval`) is a string, not a valid `duration`",
            "`activity-sample-hold` takes 4 arguments, not 1",
        ]
    );

    let mut demanded = Demanded::default();
    demanded.read(SampleView::LOAD);
    let plain = definition.demand(&demanded, &mut |_| {});
    assert_eq!(
        plain.rate(SampleView::LOAD),
        Some(Duration::from_secs(2)),
        "the default"
    );
    let mut demanded = Demanded::default();
    demanded.call("Sample", "load-every", vec![Value::Number(5000.0)], 1.0);
    let lone = definition.demand(&demanded, &mut |_| {});
    assert_eq!(
        lone.rate(SampleView::LOAD),
        Some(Duration::from_secs(5)),
        "no plain read"
    );
    assert_eq!(
        definition.demand(&Demanded::default(), &mut |_| {}),
        Demand::default()
    );
}

#[test]
fn a_has_read_keeps_a_slower_rate_and_a_rate_ask_has_a_floor() {
    let definition = Sample::definition();
    // `if S.has-load: Text { text: S.load-every(5s).total }`
    let mut demanded = Demanded::default();
    demanded.call("Sample", "load-every", vec![Value::Number(5000.0)], 1.0);
    demanded.read_presence(SampleView::LOAD);
    let guarded = definition.demand(&demanded, &mut |_| {});
    assert_eq!(
        guarded.rate(SampleView::LOAD),
        Some(Duration::from_secs(5)),
        "a read of `has-load` beside a rate ask"
    );
    let mut demanded = Demanded::default();
    demanded.read_presence(SampleView::LOAD);
    let presence = definition.demand(&demanded, &mut |_| {});
    assert_eq!(
        presence.rate(SampleView::LOAD),
        Some(Duration::from_secs(2)),
        "a read of `has-load` alone asks for the default"
    );
    let mut demanded = Demanded::default();
    demanded.call("Sample", "load-every", vec![Value::Number(1.0)], 1.0);
    let fast = definition.demand(&demanded, &mut |_| {});
    assert_eq!(
        fast.rate(SampleView::LOAD),
        Some(Duration::from_millis(100)),
        "the floor"
    );
}

#[test]
fn work_is_a_table_of_needs_and_state() {
    let service = Sample {
        backend: Arc::default(),
    };
    assert_eq!(
        service.work(&Needs::default()).described(),
        Vec::<String>::new()
    );
    let needs = Needs::default()
        .read_every(SampleView::LOAD, Duration::from_secs(1))
        .place(SampleServer)
        .query(Lookup { text: "lp".into() });
    assert_eq!(
        service.work(&needs).described(),
        [
            "load[()](1s, ())",
            "server[()](held, ())",
            "lookup[Lookup { text: \"lp\" }](held, ())",
        ]
    );
}

#[test]
fn events_convert_for_delivery() {
    let definition = Sample::definition();
    let event = LevelChanged {
        id: "a".into(),
        level: Level::PowerOff,
    };
    let (declared, arguments) = definition.event(&event).unwrap();
    assert_eq!(declared.callback, "sample-level-changed");
    assert_eq!(declared.global, "Sample");
    assert_eq!(
        arguments,
        [Value::from("a"), Value::variant("SampleLevel", "power-off")]
    );
    assert!(definition.event(&Rescan).is_none(), "not an event");
}

#[test]
fn tables_map_elements_events_and_globals_and_refuse_duplicates() {
    let definition = Sample::definition();
    let tables = Tables::new([&definition]).unwrap();
    let hold = tables.element("SampleHold").unwrap();
    assert_eq!((hold.global, hold.logic_only), ("Sample", false));
    assert!(tables.element("SampleServer").unwrap().logic_only);
    assert_eq!(tables.event("sample-level-changed"), Some("Sample"));
    assert_eq!(tables.event("no-such-event"), None);
    assert_eq!(
        tables.globals().collect::<Vec<_>>(),
        [
            ("Sample", "sample"),
            ("Levels", "sample"),
            ("Tally", "sample")
        ]
    );
    assert_eq!(tables.service("Sample"), Some("sample"));
    assert_eq!(
        tables.service("Levels"),
        Some("sample"),
        "one actor, two globals"
    );
    assert_eq!(
        tables.needed().collect::<Vec<_>>(),
        [(
            "Levels",
            atria_core::definition::Needed::WithKind("LockWindow")
        )]
    );
    assert_eq!(
        definition.logic_only().collect::<Vec<_>>(),
        ["SampleServer"]
    );

    let again = Sample::definition();
    let error = Tables::new([&definition, &again])
        .err()
        .map(|error| error.to_string());
    assert_eq!(error.as_deref(), Some("`sample` declares `Sample` twice"));
}

#[test]
fn a_service_keeps_its_globals_and_their_callbacks_apart() {
    let definition = Sample::definition();
    let names: Vec<&str> = definition
        .globals
        .iter()
        .map(|global| global.name)
        .collect();
    assert_eq!(names, ["Sample", "Levels", "Tally"]);
    let levels = &definition.globals[1];
    let actions: Vec<&str> = levels.actions.iter().map(|action| action.name).collect();
    assert_eq!(actions, ["set-loud"], "the action that names its global");
    assert!(levels.events.is_empty() && levels.queries.is_empty());
    for global in &definition.globals {
        assert!(global.callable("reconnect").is_none(), "an internal action");
    }
    let reconnect = definition.internal_action("reconnect").unwrap();
    assert!(reconnect.parse(&[], None).is_ok(), "parsed by its name");
    assert!(definition.internal_action("rescan").is_none(), "a callback");
    let mut demanded = Demanded::default();
    demanded.read(LevelsView::LOUD);
    let demand = definition.demand(&demanded, &mut |_| {});
    assert!(demand.reads(LevelsView::LOUD));
    assert_eq!(LevelsView::LOUD.index, 0);
    assert!(!demand.reads(SampleView::LOAD));

    // a definition built by hand: an event's type is its global's
    let shared = Definition::new("shared")
        .global(GlobalDef::new::<LevelsView, SampleState>().event::<LevelChanged>());
    let sample = Definition::new("sample").global(global().unwrap());
    let error = Tables::new([&shared, &sample])
        .err()
        .map(|error| error.to_string());
    assert_eq!(
        error.as_deref(),
        Some("`SampleLevel` is declared by both `Levels` and `Sample`")
    );
}

#[tokio::test]
async fn an_internal_action_and_another_globals_reach_the_one_actor() {
    LocalSet::new()
        .run_until(async {
            let backend = Arc::new(Backend::default());
            let local = Local::<Sample>::start(Arc::clone(&backend));
            let mut snapshot = local.spawned.snapshot.clone();
            // a command sent while the service starts is dropped: wait for it
            local.spawned.mailbox.settled().await;
            let definition = Sample::definition();
            let set_loud = definition.globals[1].actions[0]
                .parse(&[Value::Bool(true)], None)
                .unwrap();
            local.spawned.mailbox.send(set_loud);
            local.spawned.mailbox.act(Reconnect);
            tokio::time::timeout(
                Duration::from_secs(5),
                snapshot.wait_for(|snapshot| snapshot.level == Level::Loud),
            )
            .await
            .unwrap()
            .unwrap();
            local.shutdown().await;
            assert!(backend.calls().contains(&"reconnect"));
        })
        .await;
}

#[tokio::test]
async fn the_service_takes_actions_from_its_mailbox_and_answers_its_asks() {
    LocalSet::new()
        .run_until(async {
            let backend = Arc::new(Backend::default());
            let local = Local::<Sample>::start(Arc::clone(&backend));
            let mut snapshot = local.spawned.snapshot.clone();
            let global = global().unwrap();
            let action = global.actions[0]
                .parse(
                    &[Value::from("b"), Value::variant("SampleLevel", "loud")],
                    None,
                )
                .unwrap();
            local.spawned.mailbox.send(action);
            let lookup = global.queries[0].parse(&[Value::from("Be")], 1.0).unwrap();
            local.spawned.mailbox.demand(Demand {
                wants: Wants::default(),
                queries: vec![lookup.clone()],
            });
            let answered = tokio::time::timeout(
                Duration::from_secs(5),
                snapshot.wait_for(|snapshot| {
                    snapshot.answers.contains_key(&lookup)
                        && snapshot.items.iter().any(|item| item.level == Level::Loud)
                }),
            )
            .await
            .unwrap()
            .unwrap()
            .clone();
            assert_eq!(backend.levels(), [("b".to_owned(), Level::Loud)]);
            let answer = answered.answers[&lookup].to_value();
            let names: Vec<_> = answer
                .as_list()
                .unwrap()
                .iter()
                .filter_map(|item| item.field("name").and_then(Value::as_str))
                .collect();
            assert_eq!(names, ["Beta"]);
            local.shutdown().await;
        })
        .await;
}

/// How often a [`Numbered`] query was compared, in the one test that uses it.
static COMPARED: AtomicUsize = AtomicUsize::new(0);

/// The answer to a number, a query that counts its comparisons.
#[derive(Debug, Clone, Query)]
#[query(answer = u32)]
pub struct Numbered {
    /// The number.
    pub number: u32,
}

impl PartialEq for Numbered {
    fn eq(&self, other: &Self) -> bool {
        COMPARED.fetch_add(1, Ordering::SeqCst);
        self.number == other.number
    }
}

#[test]
fn an_answer_is_found_by_its_hash_without_an_ask() {
    let global = GlobalDef::new::<SampleView, SampleState>().query::<Numbered>();
    let answers: HashMap<AnyQuery, Answer> = (0..200)
        .map(|number| (AnyQuery::new(Numbered { number }), Answer::new(number)))
        .collect();
    COMPARED.store(0, Ordering::SeqCst);
    for number in 0..200 {
        let found = global.queries[0]
            .answer(&[Value::Number(f64::from(number))], 1.0, &answers)
            .unwrap();
        assert_eq!(found.and_then(Answer::get::<u32>), Some(&number));
    }
    let compared = COMPARED.load(Ordering::SeqCst);
    assert!(
        compared <= 2 * 200,
        "{compared} comparisons for 200 lookups"
    );
    let snapshot = Snapshot {
        query_failures: Arc::default(),
        value: Arc::new(()),
        answers: Arc::new(answers),
    };
    assert_eq!(snapshot.answer_of(&Numbered { number: 7 }), Some(&7));
    assert_eq!(snapshot.answer_of(&Numbered { number: 200 }), None);
}

#[tokio::test]
async fn an_event_reaches_the_windows_after_the_state_that_caused_it() {
    LocalSet::new()
        .run_until(async {
            let mut local = Local::<Sample>::start(Arc::default());
            local.spawned.mailbox.act(SetLevel {
                id: "a".into(),
                level: Level::Loud,
            });
            let event = tokio::time::timeout(Duration::from_secs(5), local.spawned.events.next())
                .await
                .unwrap()
                .unwrap();
            let shown = local.spawned.snapshot.borrow().clone();
            assert_eq!(shown.items[0].level, Level::Loud, "the state came first");
            let definition = Sample::definition();
            let (declared, arguments) = definition.event(&*event).unwrap();
            assert_eq!(declared.callback, "sample-level-changed");
            assert_eq!(
                arguments,
                [Value::from("a"), Value::variant("SampleLevel", "loud")]
            );
            local.shutdown().await;
        })
        .await;
}

#[test]
fn a_handler_called_as_a_method_keeps_its_events() {
    let mut sample = Sample {
        backend: Arc::default(),
    };
    let mut ctx = Ctx::detached();
    ctx.publish(SampleState {
        items: vec![item("a", "Alpha")],
        ..SampleState::default()
    });
    let set = |level| SetLevel {
        id: "a".into(),
        level,
    };
    sample.set_level(set(Level::Loud), &mut ctx).unwrap();
    sample.set_level(set(Level::Loud), &mut ctx).unwrap();
    let levels: Vec<Level> = ctx
        .emitted::<LevelChanged>()
        .map(|event| event.level)
        .collect();
    assert_eq!(levels, [Level::Loud], "only a change is an event");
    sample.open(
        Open {
            id: "a".into(),
            token: Some("token".into()),
        },
        &mut ctx,
    );
    assert_eq!(ctx.emitted::<Opened>().count(), 1);
    let replies: Vec<bool> = Sample::definition().globals[0]
        .events
        .iter()
        .map(|event| event.reply)
        .collect();
    assert_eq!(replies, [false, true], "only `Opened` answers the caller");
    assert_eq!(
        sample.backend.opened(),
        [("a".to_owned(), Some("token".to_owned()))]
    );
    sample.poke(Poke {
        x: Length(1.5),
        y: Length(2.0),
    });
    assert_eq!(sample.backend.poked(), [(1.5, 2.0)]);
}

#[test]
fn a_function_is_answered_at_once_with_the_globals_context() {
    let global = global().unwrap();
    let Some(Callable::Function(name)) = global.callable("level-name") else {
        panic!("level-name is a function");
    };
    assert_eq!((name.name, name.returns.as_ref()), ("level-name", "string"));
    let contexts = global.contexts();
    let loud = [Value::variant("SampleLevel", "loud")];
    assert_eq!(name.call(&contexts, &loud, 1.0), Ok(Value::from("loud")));
    assert_eq!(name.call(&contexts, &loud, 1.0), Ok(Value::from("loud")));
    assert_eq!(
        name.call(&contexts, &[Value::from("loud")], 1.0)
            .err()
            .map(|error| error.to_string())
            .as_deref(),
        Some("`level-name` argument 1 (`level`) is a string, not a valid `SampleLevel`")
    );
    // the contexts are the global's, made once and shared by its calls: the view's images,
    // `level-name`'s names and `search`'s `()`
    let asked = format!("{contexts:?}");
    assert_eq!(asked, "Contexts { count: 3, .. }");
    assert_eq!(
        name.call(&Contexts::default(), &loud, 1.0),
        Ok(Value::from("loud")),
        "a context it lacks is made for the call"
    );
    let source = global.slint();
    assert!(
        source.contains("pure callback level-name(level: SampleLevel) -> string;"),
        "{source}"
    );
    let demand = Sample::definition().demand(
        &{
            let mut demanded = Demanded::default();
            demanded.call("Sample", "level-name", loud.to_vec(), 1.0);
            demanded
        },
        &mut |_| {},
    );
    assert_eq!(
        demand,
        Demand::default(),
        "a function asks the service nothing"
    );
}

/// The global's contexts after it showed `state`, and what the show set, by index.
fn shown_with(
    global: &GlobalDef,
    contexts: &Contexts,
    shown: &mut Shown,
    state: Option<SampleState>,
) -> Vec<(usize, Value)> {
    let state: Option<Arc<dyn std::any::Any + Send + Sync>> =
        state.map(|state| Arc::new(state) as _);
    let mut set = Vec::new();
    global.show_with(state.as_ref(), shown, contexts, &mut |index, value| {
        set.push((index, value));
    });
    set
}

#[test]
fn a_view_makes_its_pictures_in_the_globals_context_once_per_pixels() {
    let global = global().unwrap();
    let contexts = global.contexts();
    let mut shown = Shown::default();
    let badge = atria_core::Pixels::new(1, 1, &[9; 4]).unwrap();
    let with_badge = |badge: Option<atria_core::Pixels>| SampleState {
        badge,
        ..SampleState::default()
    };
    let badge_index = 7;
    let first = shown_with(
        &global,
        &contexts,
        &mut shown,
        Some(with_badge(Some(badge.clone()))),
    );
    let picture = first
        .iter()
        .find_map(|(index, value)| (*index == badge_index).then_some(value.clone()));
    assert_matches!(picture, Some(Value::Image(Some(_))), "{first:?}");
    assert_eq!(
        shown_with(
            &global,
            &contexts,
            &mut shown,
            Some(with_badge(Some(badge.clone())))
        ),
        [],
        "the same pixels are the same picture, which sets nothing"
    );
    assert_eq!(contexts.cache_stats()[0].entries, 1);

    let other = atria_core::Pixels::new(1, 1, &[9; 4]).unwrap();
    let set = shown_with(
        &global,
        &contexts,
        &mut shown,
        Some(with_badge(Some(other))),
    );
    assert_eq!(set.len(), 1, "other pixels are another picture");
    assert_ne!(set.first().map(|(_, value)| value.clone()), picture);

    shown_with(&global, &contexts, &mut shown, Some(with_badge(None)));
    assert_eq!(
        contexts.cache_stats()[0].entries,
        0,
        "a pass that doesn't ask for the badge drops its picture"
    );
}

#[test]
fn a_function_over_the_state_answers_at_once_from_the_state_shown_last() {
    let global = global().unwrap();
    let Some(Callable::Function(search)) = global.callable("search") else {
        panic!("search is a function");
    };
    assert!(search.over_state);
    let Some(Callable::Function(level_name)) = global.callable("level-name") else {
        panic!("level-name is a function");
    };
    assert!(!level_name.over_state, "its answer doesn't read the state");
    let contexts = global.contexts();
    let alpha = [Value::from("Al")];
    assert_eq!(
        search.call(&contexts, &alpha, 1.0),
        Ok(Value::List(Vec::new())),
        "the state's default before one is shown: an answer, never a pending one"
    );
    let mut shown = Shown::default();
    let state = SampleState {
        items: vec![item("a", "Alpha"), item("b", "Beta")],
        ..SampleState::default()
    };
    shown_with(&global, &contexts, &mut shown, Some(state));
    let found = search.call(&contexts, &alpha, 1.0).unwrap();
    let names: Vec<&str> = found
        .as_list()
        .unwrap_or_default()
        .iter()
        .filter_map(|row| row.field("name")?.as_str())
        .collect();
    assert_eq!(names, ["Alpha"], "in the same call");
    shown_with(&global, &contexts, &mut shown, None);
    assert_eq!(
        search.call(&contexts, &alpha, 1.0),
        Ok(Value::List(Vec::new())),
        "the default again while the view shows its own"
    );
    let source = global.slint();
    assert!(
        source.contains("Answered at once from the service's latest state"),
        "{source}"
    );
    let demand = Sample::definition().demand(
        &{
            let mut demanded = Demanded::default();
            demanded.call("Sample", "search", alpha.to_vec(), 1.0);
            demanded
        },
        &mut |_| {},
    );
    assert!(demand.queries.is_empty(), "it asks the service nothing");
    assert!(
        demand.reads(SampleView::ITEMS),
        "a call reads the properties the function declares"
    );
    assert_eq!(
        Sample::definition().demand(&Demanded::default(), &mut |_| {}),
        Demand::default(),
        "no call, no read"
    );
}

#[test]
fn a_function_over_the_state_has_an_attempt_worked_out_from_the_state() {
    use atria_core::definition::AttemptStatus;
    let global = global().unwrap();
    let Some(Callable::FunctionAttempt(search)) = global.callable("search-attempt") else {
        panic!("search-attempt is a function's attempt");
    };
    let contexts = global.contexts();
    let status = |text: &str| {
        let attempt = search
            .call_attempt(&contexts, &[Value::from(text)], 1.0)
            .unwrap();
        (
            attempt.status,
            attempt.failed.map(|failed| failed.reason.to_string()),
        )
    };
    assert_eq!(
        status("Al"),
        (AttemptStatus::Busy, None),
        "no state shown yet"
    );
    let mut shown = Shown::default();
    let state = SampleState {
        items: vec![item("a", "Alpha"), item("b", "Beta")],
        ..SampleState::default()
    };
    shown_with(&global, &contexts, &mut shown, Some(state));
    assert_eq!(status("Al"), (AttemptStatus::Done, None));
    assert_eq!(
        status("Zeta"),
        (AttemptStatus::Failed, Some("not-found".to_owned()))
    );
    let demand = Sample::definition().demand(
        &{
            let mut demanded = Demanded::default();
            demanded.call("Sample", "search-attempt", vec![Value::from("Al")], 1.0);
            demanded
        },
        &mut |_| {},
    );
    assert!(demand.queries.is_empty(), "it asks the service nothing");
    assert!(
        demand.reads(SampleView::ITEMS),
        "its attempt reads what the answer reads"
    );
}

#[test]
fn a_query_takes_the_windows_scale_and_leaves_it_out_of_the_signature() {
    let global = global().unwrap();
    let ask = Magnified::parse(&[Value::from("a")], 2.0).unwrap();
    assert_eq!(ask.window_scale, 2.0);
    assert_eq!(ask.to_values(), [Value::from("a")], "no argument");
    let source = global.slint();
    assert!(
        source.contains("pure callback magnified(id: string) -> string;"),
        "{source}"
    );
    let mut demanded = Demanded::default();
    for scale in [1.0, 2.0, 2.0] {
        demanded.call("Sample", "magnified", vec![Value::from("a")], scale);
    }
    let demand = Sample::definition().demand(&demanded, &mut |_| {});
    let mut scales: Vec<f32> = demand
        .queries::<Magnified>()
        .map(|ask| ask.window_scale)
        .collect();
    scales.sort_by(f32::total_cmp);
    assert_eq!(scales, [1.0, 2.0], "two scales are two asks");
}

#[tokio::test]
async fn a_handler_reads_a_placed_elements_parameters_from_the_demand() {
    LocalSet::new()
        .run_until(async {
            let backend = Arc::new(Backend::default());
            let local = Local::<Sample>::start(Arc::clone(&backend));
            let holding = |items: &[&str]| {
                Demand::default().place(SampleHold {
                    items: items.iter().map(|&item| item.to_owned()).collect(),
                    ..SampleHold::default()
                })
            };
            local.spawned.mailbox.settled().await;
            local.spawned.mailbox.demand(holding(&["a"]));
            local.spawned.mailbox.act(Rescan);
            local.spawned.mailbox.settled().await;
            local.spawned.mailbox.demand(holding(&[]));
            local.spawned.mailbox.act(Rescan);
            local.spawned.mailbox.settled().await;
            let rescans: Vec<&str> = backend
                .calls()
                .into_iter()
                .filter(|call| call.starts_with("rescan"))
                .collect();
            assert_eq!(rescans, ["rescan the held", "rescan"]);
            local.shutdown().await;
        })
        .await;
}

#[tokio::test]
async fn a_settled_actor_has_handled_what_came_before_and_emitted_its_events() {
    LocalSet::new()
        .run_until(async {
            let mut local = Local::<Sample>::start(Arc::default());
            let set = |level| SetLevel {
                id: "a".into(),
                level,
            };
            local.spawned.mailbox.act(set(Level::Quiet));
            local.spawned.mailbox.settled().await;
            assert!(
                local.spawned.events.try_next().is_none(),
                "no change, no event"
            );
            local.spawned.mailbox.act(set(Level::Loud));
            assert!(local.spawned.events.try_next().is_none(), "not handled yet");
            local.spawned.mailbox.settled().await;
            let event = local.spawned.events.try_next();
            assert!(
                event.is_some_and(|event| event.is::<LevelChanged>()),
                "handled, with its event out"
            );
            local.shutdown().await;
        })
        .await;
}

#[test]
fn a_generated_file_imports_the_library_attempt_status_and_declares_none() {
    let global = global().unwrap();
    let text = global.slint();
    assert!(
        text.contains("import { AttemptStatus } from \"attempt.slint\";"),
        "{text}"
    );
    assert!(!text.contains("export enum AttemptStatus"), "{text}");
    assert!(text.contains("export struct SampleAttempt {"), "{text}");
    assert!(text.contains("export enum SampleFailureReason {"), "{text}");
    assert!(
        !global.exports().contains(&"AttemptStatus".into()),
        "an import is nobody's export"
    );
    assert_eq!(text.matches("export struct SampleAttempt").count(), 1);
}

#[test]
fn a_demand_is_built_from_what_a_window_does() {
    let demand = Demand::default()
        .read(SampleView::LOUD)
        .read_every(SampleView::LOAD, Duration::from_secs(2))
        .query(Lookup { text: "lp".into() })
        .query(Lookup { text: "lp".into() });
    assert!(demand.reads(SampleView::LOUD));
    assert_eq!(demand.rate(SampleView::LOUD), None, "a plain read");
    assert_eq!(demand.rate(SampleView::LOAD), Some(Duration::from_secs(2)));
    assert_eq!(demand.queries::<Lookup>().count(), 1, "each once");
}

#[test]
fn an_attempt_value_reads_its_failure_as_the_reason_says() {
    use atria_core::definition::{AttemptValue, Failed, Shared};
    let failed = AttemptValue::failed(Failed::shared(Shared::NotFound, "gone"));
    assert_eq!(
        failed.failure::<SampleFailureReason>(),
        Some(Failure::new(SampleFailureReason::NotFound, "gone"))
    );
    assert_eq!(AttemptValue::DONE.failure::<SampleFailureReason>(), None);
    let other = AttemptValue::failed(Failed {
        reason: "not-a-variant".into(),
        detail: String::new(),
    });
    assert_eq!(other.failure::<SampleFailureReason>(), None);
}

#[test]
fn a_wait_is_written_with_its_unit() {
    assert_eq!(Sample::definition().wait, Duration::from_millis(1500));
}

#[test]
fn an_attempt_callback_is_declared_and_found_by_name() {
    let global = global().unwrap();
    let Some(Callable::ActionAttempt(action)) = global.callable("set-level-attempt") else {
        panic!("not an action's attempt");
    };
    assert_eq!(action.name, "set-level");
    let decl = action.attempt.unwrap();
    assert_eq!(decl.target, [0], "the id names the target, not the level");
    assert_matches!(
        global.callable("lookup-attempt"),
        Some(Callable::QueryAttempt(query)) if query.name == "lookup"
    );
    assert!(global.callable("rescan-attempt").is_none(), "opt-in");
    let types = global.attempts.as_ref().unwrap();
    assert_eq!(types.attempt_type, "SampleAttempt");
    assert_eq!(types.reason_type, "SampleFailureReason");
    let value = types.value(&atria_core::definition::AttemptValue::failed(
        atria_core::definition::Failed::shared(atria_core::definition::Shared::NotFound, "gone"),
    ));
    assert_eq!(
        value.field("status"),
        Some(&Value::variant("AttemptStatus", "failed"))
    );
    assert_eq!(
        value
            .field("failure")
            .and_then(|failure| failure.field("reason")),
        Some(&Value::variant("SampleFailureReason", "not-found"))
    );
    let unknown = types.value(&atria_core::definition::AttemptValue::failed(
        atria_core::definition::Failed {
            reason: "not-a-variant".into(),
            detail: String::new(),
        },
    ));
    assert_eq!(
        unknown
            .field("failure")
            .and_then(|failure| failure.field("reason")),
        Some(&Value::variant("SampleFailureReason", "failed")),
        "a reason of another enum shows as failed"
    );
}

#[test]
fn a_query_attempt_alone_demands_the_query() {
    let definition = Sample::definition();
    let mut demanded = Demanded::default();
    demanded.call("Sample", "lookup-attempt", vec![Value::from("lp")], 1.0);
    demanded.call("Sample", "lookup", vec![Value::from("lp")], 1.0);
    demanded.call("Sample", "set-level-attempt", vec![Value::from("a")], 1.0);
    let demand = definition.demand(&demanded, &mut |error| panic!("{error}"));
    assert_eq!(
        demand.queries.len(),
        1,
        "the attempt and the query are one ask"
    );
    assert_eq!(
        demand.queries[0],
        AnyQuery::new(Lookup { text: "lp".into() })
    );
}

#[test]
fn the_watched_attempts_are_the_actions_called_with_their_targets() {
    let definition = Sample::definition();
    let mut demanded = Demanded::default();
    demanded.call("Sample", "set-level-attempt", vec![Value::from("a")], 1.0);
    demanded.call("Sample", "set-level-attempt", vec![Value::from("a")], 2.0);
    demanded.call("Sample", "set-level-attempt", vec![Value::from("b")], 1.0);
    demanded.call("Sample", "lookup-attempt", vec![Value::from("x")], 1.0);
    demanded.call("Other", "set-level-attempt", vec![Value::from("c")], 1.0);
    let keys = definition.watched(&demanded);
    let key =
        |id: &str| AttemptKey::new("Sample", "set-level", [TargetValue::of(&Value::from(id))]);
    assert_eq!(
        keys,
        [key("a"), key("b")],
        "once each, queries are not here"
    );
}

#[test]
fn the_second_global_of_a_service_imports_the_reason_the_first_declares() {
    let mut globals = Sample::definition().globals;
    let levels = globals
        .remove(1)
        .attempts::<LevelsView, SampleFailureReason>();
    let sample = globals.remove(0);
    let both = Definition::new("sample").global(sample).global(levels);
    let (first, second) = (both.globals[0].slint(), both.globals[1].slint());
    assert!(first.contains("export enum SampleFailureReason"), "{first}");
    for name in ["SampleFailureReason", "SampleFailure"] {
        assert!(
            second.contains(&format!("import {{ {name} }} from \"sample.slint\";")),
            "{second}"
        );
        assert!(
            !second.contains(&format!("export {} {name}", "struct")),
            "{second}"
        );
    }
    assert!(
        !second.contains("export enum SampleFailureReason"),
        "{second}"
    );
    assert!(second.contains("export struct LevelAttempt"), "{second}");
    assert!(second.contains("import { AttemptStatus }"), "{second}");
}

/// An action named like an attempt, which the framework refuses.
#[derive(Debug, atria_core::definition::Action)]
#[action(command)]
struct RetryAttempt;

#[test]
fn no_callback_name_ends_in_attempt() {
    let definition = Sample::definition();
    for global in &definition.globals {
        assert_eq!(global.stray_attempts(), Vec::<&str>::new());
    }
    let stray = GlobalDef::new::<SampleView, SampleState>().action::<RetryAttempt>();
    assert_eq!(stray.stray_attempts(), ["retry-attempt"]);
}

#[test]
fn a_query_failure_keeps_the_last_answer_and_goes_with_a_new_one() {
    use atria_core::actor::Ctx;
    use atria_core::definition::Shared;
    let lookup = Lookup { text: "a".into() };
    let mut ctx = Ctx::<Sample>::detached();
    ctx.set_needs(&Needs::default().query(lookup.clone()));
    ctx.answer(&lookup, vec![item("a", "Alpha")]);
    ctx.fail(
        &lookup,
        Failure::<SampleFailureReason>::shared(Shared::NotFound, "gone"),
    );
    assert_eq!(
        ctx.answer_of(&lookup).map(Vec::len),
        Some(1),
        "the answer stays"
    );
    assert_eq!(
        ctx.failure_of::<_, SampleFailureReason>(&lookup)
            .map(|failure| failure.reason),
        Some(SampleFailureReason::NotFound)
    );
    ctx.answer(&lookup, vec![]);
    assert_eq!(
        ctx.failure_of::<_, SampleFailureReason>(&lookup),
        None,
        "an answer ends the failure"
    );
    // a query nobody asks is dropped
    let other = Lookup { text: "b".into() };
    ctx.fail(
        &other,
        Failure::<SampleFailureReason>::shared(Shared::Failed, "x"),
    );
    assert_eq!(ctx.failure_of::<_, SampleFailureReason>(&other), None);
}

#[test]
fn the_same_answer_after_a_failure_ends_the_failure() {
    use atria_core::actor::Ctx;
    use atria_core::definition::Shared;
    let lookup = Lookup { text: "a".into() };
    let mut ctx = Ctx::<Sample>::detached();
    ctx.set_needs(&Needs::default().query(lookup.clone()));
    ctx.answer(&lookup, vec![item("a", "Alpha")]);
    ctx.fail(
        &lookup,
        Failure::<SampleFailureReason>::shared(Shared::Failed, "gone"),
    );
    // the answer is the one it already holds, and the source works again
    ctx.answer(&lookup, vec![item("a", "Alpha")]);
    assert_eq!(ctx.failure_of::<_, SampleFailureReason>(&lookup), None);
}

#[tokio::test]
async fn a_call_the_service_keeps_open_stays_busy_until_it_ends() {
    use atria_core::definition::{AttemptKey, AttemptStatus, TargetValue};
    LocalSet::new()
        .run_until(async {
            let backend = Arc::new(Backend::default());
            backend.hold(true);
            let attempts = Attempts::new(Duration::from_secs(10), Arc::new(|| {}));
            let local = Local::<Sample>::start_with(Arc::clone(&backend), Arc::clone(&attempts));
            local.spawned.mailbox.settled().await;
            let key = AttemptKey::new("Sample", "set-level", [TargetValue::of(&Value::from("a"))]);
            let Began::Started(call) = attempts.begin(&key, 1, false, true) else {
                panic!("not started");
            };
            let set = SetLevel {
                id: "a".into(),
                level: Level::Loud,
            };
            local
                .spawned
                .mailbox
                .send(atria_core::runtime::BoxedAction::new(set).with_call(call));
            local.spawned.mailbox.settled().await;
            assert_eq!(attempts.read(&key).status, AttemptStatus::Busy);
            local.spawned.mailbox.act(Release);
            local.spawned.mailbox.settled().await;
            assert_eq!(attempts.read(&key).status, AttemptStatus::Done);
            local.shutdown().await;
        })
        .await;
}

#[test]
fn slints_builtin_types_are_arguments_and_view_properties() {
    let mark = &global().unwrap().actions[5];
    let arguments = |button: &'static str, keys: Value, ink: Value| {
        [
            Value::variant("PointerEventKind", "up"),
            Value::variant("PointerEventButton", button),
            keys,
            ink,
            Value::variant("MouseCursor", "text"),
        ]
    };
    let keys = KeyboardModifiers {
        control: true,
        ..KeyboardModifiers::default()
    };
    let ink = Color {
        red: 1,
        green: 2,
        blue: 3,
        alpha: 4,
    };
    assert!(
        mark.parse(&arguments("forward", keys.to_value(), ink.to_value()), None)
            .is_ok()
    );
    for refused in [
        arguments("rear", keys.to_value(), ink.to_value()),
        arguments("left", Value::Bool(true), ink.to_value()),
        arguments("left", keys.to_value(), Value::from("#000")),
    ] {
        assert_matches!(mark.parse(&refused, None), Err(ArgumentError::Type { .. }));
    }

    let mut sample = Sample {
        backend: Arc::default(),
    };
    let mut ctx = Ctx::detached();
    let call = Mark {
        kind: PointerEventKind::Up,
        button: PointerEventButton::Forward,
        modifiers: keys,
        ink,
        cursor: MouseCursor::Text,
    };
    sample.mark(call, &mut ctx);
    assert_eq!(sample.backend.marked(), [call]);
}
