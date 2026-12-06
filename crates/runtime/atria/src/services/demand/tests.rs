//! What a use costs with many argument sets: bindings over Slint properties, without a window.

use std::cell::Cell;
use std::collections::HashMap;
use std::pin::Pin;
use std::rc::Rc;

use atria_core::definition::{Answer, AnyQuery, PropertyId, Value};
use i_slint_core::Property;

use super::{Held, Read, Use};
use crate::services::tests::sample::Lookup;

thread_local! {
    /// The argument sets compared and copied, which the cost test counts.
    pub(crate) static ARGUMENT_WORK: Cell<u64> = const { Cell::new(0) };
}

fn work() -> u64 {
    ARGUMENT_WORK.with(Cell::get)
}

fn reset() {
    ARGUMENT_WORK.with(|work| work.set(0));
}

#[test]
fn asks_with_many_argument_sets_cost_one_comparison_each_and_a_quiet_settle_copies_none() {
    const SETS: u64 = 200;
    let usage = Rc::new(Use::new(0, "Sample", Vec::new()));
    usage.set_counting(true);
    let parsed = Rc::new(Cell::new(0_u64));
    // what every binding reads, so that all run again when it changes
    let pass = Rc::pin(Property::new(0_u32));
    let answers: Rc<HashMap<AnyQuery, Answer>> = Rc::default();
    let bindings: Vec<Pin<Rc<Property<bool>>>> = (0..SETS)
        .map(|at| {
            let binding = Rc::pin(Property::new(false));
            let (usage, parsed, pass) = (Rc::clone(&usage), Rc::clone(&parsed), Pin::clone(&pass));
            let answers = Rc::clone(&answers);
            binding.as_ref().set_binding(move || {
                pass.as_ref().get();
                let text = format!("row {at}");
                let arguments = [Value::from(text.as_str())];
                let (answer, _, _) = usage.ask(
                    "lookup",
                    &arguments,
                    1.0,
                    || {
                        parsed.update(|n| n + 1);
                        Some(AnyQuery::new(Lookup { text }))
                    },
                    Some(&answers),
                );
                answer.is_some()
            });
            binding
        })
        .collect();
    let evaluate = || {
        for binding in &bindings {
            binding.as_ref().get();
        }
    };
    evaluate();
    assert!(usage.settle(), "the first settle counts the calls");
    assert_eq!(usage.counted().1.len(), usize::try_from(SETS).unwrap());

    reset();
    pass.as_ref().set(1);
    evaluate();
    let compared = work();
    assert!(
        compared <= SETS + SETS / 10,
        "{compared} comparisons for a pass over {SETS} argument sets"
    );

    reset();
    for _ in 0..60 {
        assert!(!usage.settle(), "nothing changed");
    }
    assert_eq!(work(), 0, "a frame copies no argument set");

    let answered: HashMap<AnyQuery, Answer> = (0..SETS)
        .step_by(2)
        .map(|at| {
            (
                AnyQuery::new(Lookup {
                    text: format!("row {at}"),
                }),
                Answer::new(1_u32),
            )
        })
        .collect();
    usage.answers_changed(&answered, &HashMap::new(), true);
    assert_eq!(
        parsed.get(),
        SETS,
        "each call parsed once, when its probe was made"
    );
    for (at, binding) in bindings.iter().enumerate() {
        assert_eq!(
            binding.as_ref().is_dirty(),
            at % 2 == 0,
            "row {at} runs again only for an answer that came"
        );
    }
}

#[test]
fn two_runs_of_a_binding_over_an_unchanged_image_answer_give_the_same_picture() {
    use atria_core::{ImageAnswer, Pixels};

    let usage = Use::new(0, "Sample", Vec::new());
    let ask = AnyQuery::new(Lookup {
        text: "icon".to_owned(),
    });
    let pixels = Pixels::new(1, 1, &[3; 4]).unwrap();
    let mut answers: HashMap<AnyQuery, Answer> = HashMap::new();
    answers.insert(ask.clone(), Answer::new(ImageAnswer(Some(pixels.clone()))));
    let picture = |answers: &HashMap<AnyQuery, Answer>| {
        let (_, shown, _) = usage.ask("lookup", &[], 1.0, || Some(ask.clone()), Some(answers));
        match shown.as_deref() {
            Some(Value::Image(Some(picture))) => picture.clone(),
            other => panic!("not a picture: {other:?}"),
        }
    };
    let first = picture(&answers);
    assert_eq!(picture(&answers), first, "an answer that stays");
    // the same pixels in a new answer are equal, so the picture stays
    answers.insert(ask.clone(), Answer::new(ImageAnswer(Some(pixels))));
    assert_eq!(picture(&answers), first);
    let other = Pixels::new(1, 1, &[3; 4]).unwrap();
    answers.insert(ask.clone(), Answer::new(ImageAnswer(Some(other))));
    assert_ne!(picture(&answers), first, "a changed answer");
}

#[test]
fn a_binding_woken_by_a_new_answer_reads_the_new_value() {
    let usage = Use::new(0, "Sample", Vec::new());
    let ask = AnyQuery::new(Lookup {
        text: "row".to_owned(),
    });
    let mut answers: HashMap<AnyQuery, Answer> = HashMap::new();
    answers.insert(ask.clone(), Answer::new(1_u32));
    let read = |answers: &HashMap<AnyQuery, Answer>| {
        usage
            .ask("lookup", &[], 1.0, || Some(ask.clone()), Some(answers))
            .1
    };
    let first = read(&answers);
    answers.insert(ask.clone(), Answer::new(2_u32));
    usage.answers_changed(&answers, &HashMap::new(), true);
    assert_ne!(read(&answers), first, "the value of the answer before");
}

#[test]
fn a_list_answer_keeps_its_model_when_it_changes() {
    let usage = Use::new(0, "Sample", Vec::new());
    let ask = AnyQuery::new(Lookup {
        text: "rows".to_owned(),
    });
    let mut answers: HashMap<AnyQuery, Answer> = HashMap::new();
    answers.insert(ask.clone(), Answer::new(vec![1_u32, 2]));
    let model = |answers: &HashMap<AnyQuery, Answer>| {
        usage
            .ask("lookup", &[], 1.0, || Some(ask.clone()), Some(answers))
            .2
            .expect("a list answer has a model")
    };
    let first = model(&answers);
    answers.insert(ask.clone(), Answer::new(vec![1_u32, 3]));
    usage.answers_changed(&answers, &HashMap::new(), true);
    assert!(
        Rc::ptr_eq(&model(&answers), &first),
        "a `for` keeps its rows"
    );
    answers.insert(ask.clone(), Answer::new(7_u32));
    assert!(
        usage
            .ask("lookup", &[], 1.0, || Some(ask.clone()), Some(&answers))
            .2
            .is_none(),
        "only a list has a model"
    );
}

/// A use of `Sample` with three read-tracked properties, the last of them a presence read; no
/// binding reads any of them.
fn unread() -> (Use, Vec<Pin<Rc<Property<slint_interpreter::Value>>>>) {
    let handles: Vec<_> = (0..3)
        .map(|_| Rc::pin(Property::new(slint_interpreter::Value::default())))
        .collect();
    let reads = handles
        .iter()
        .enumerate()
        .map(|(index, handle)| Read {
            handle: Pin::clone(handle),
            property: PropertyId::new("Sample", index),
            presence: index == 2,
        })
        .collect();
    (Use::new(0, "Sample", reads), handles)
}

#[test]
fn a_held_hidden_use_counts_all_reads_and_the_last_release_empties_it() {
    let (usage, _handles) = unread();
    assert!(
        !usage.settle(),
        "a hidden use that nothing reads counts nothing"
    );
    assert!(usage.hold(Held::All), "the hold counts the reads: a change");
    assert_eq!(
        usage.counted().0.len(),
        3,
        "every read, though no binding has one"
    );
    assert!(
        !usage.hold(Held::All),
        "a second hold counts what is counted"
    );
    assert!(!usage.release(Held::All), "one hold is left");
    assert_eq!(usage.counted().0.len(), 3);
    assert!(
        usage.release(Held::All),
        "the last release empties the use: a change"
    );
    assert_eq!(usage.counted().0.len(), 0);
    assert!(
        !usage.release(Held::All),
        "a release too many changes nothing"
    );
}

#[test]
fn a_keep_hold_leaves_what_a_window_counted_when_it_hides_until_the_release() {
    let (usage, handles) = unread();
    usage.set_counting(true);
    // a binding reads the first property
    let binding = Rc::pin(Property::new(false));
    let first = Pin::clone(handles.first().unwrap());
    binding.as_ref().set_binding(move || {
        first.as_ref().get();
        true
    });
    binding.as_ref().get();
    assert!(usage.settle());
    assert_eq!(usage.counted().0.len(), 1);
    assert!(!usage.hold(Held::Keep));
    assert!(!usage.set_counting(false), "the hold keeps it");
    assert_eq!(usage.counted().0.len(), 1);
    assert!(
        usage.release(Held::Keep),
        "the release of a hidden window empties it"
    );
    assert_eq!(usage.counted().0.len(), 0);
}

#[test]
fn a_release_in_a_window_that_counts_leaves_the_count_to_the_windows_next_settle() {
    let (usage, _handles) = unread();
    usage.hold(Held::All);
    // a handler showed the window: it counts, but has drawn nothing yet
    usage.set_counting(true);
    assert!(
        !usage.release(Held::All),
        "no gap before the window's first frame"
    );
    assert_eq!(usage.counted().0.len(), 3);
    assert!(
        usage.settle(),
        "the window's own settle counts what its bindings read"
    );
    assert_eq!(usage.counted().0.len(), 0);
}

#[test]
fn a_hold_ended_in_a_window_not_yet_visible_keeps_its_count_until_the_window_settles_visible() {
    let (usage, _handles) = unread();
    usage.hold(Held::All);
    usage.set_counting(true);
    assert!(!usage.release(Held::All));
    assert!(usage.handing_over());
    assert!(
        !usage.settle_while(true),
        "the frame before `visible` doesn't take the hold's count away"
    );
    assert_eq!(usage.counted().0.len(), 3);
    assert!(
        usage.settle_while(false),
        "the next settle counts the reads"
    );
    assert_eq!(usage.counted().0.len(), 0);
    assert!(!usage.handing_over());
}

#[test]
fn dropping_a_probe_with_a_large_picture_asks_for_one_trim() {
    use atria_core::{ImageAnswer, LARGE_PICTURE, Pixels};

    let side = 2048_u32;
    assert_eq!(u64::from(side) * u64::from(side) * 4, LARGE_PICTURE);
    let ask = |text: &str| {
        AnyQuery::new(Lookup {
            text: text.to_owned(),
        })
    };
    let (large, small) = (ask("large"), ask("small"));
    let mut answers: HashMap<AnyQuery, Answer> = HashMap::new();
    let pixels = Pixels::new(
        side,
        side,
        &vec![0; usize::try_from(LARGE_PICTURE).unwrap()],
    );
    answers.insert(large.clone(), Answer::new(ImageAnswer(pixels)));
    answers.insert(
        small.clone(),
        Answer::new(ImageAnswer(Pixels::new(1, 1, &[0; 4]))),
    );

    let usage = Use::new(0, "Sample", Vec::new());
    // nobody reads the probes' versions, so a settle drops them
    for (callback, query) in [("large", &large), ("small", &small)] {
        usage.ask(callback, &[], 1.0, || Some(query.clone()), Some(&answers));
    }
    let trims = Cell::new(0);
    usage.settle_trimming(false, || trims.update(|n| n + 1));
    assert_eq!(trims.get(), 1, "one large picture dropped");
    usage.settle_trimming(false, || trims.update(|n| n + 1));
    assert_eq!(trims.get(), 1, "nothing left to drop");

    usage.ask("small", &[], 1.0, || Some(small.clone()), Some(&answers));
    usage.settle_trimming(false, || trims.update(|n| n + 1));
    assert_eq!(trims.get(), 1, "a small picture dropped");
}
