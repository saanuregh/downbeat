//! `ChainTest` decides as the engine does where it used to differ: a time function that fails while
//! no time passes, an input with a field the task does not have, and a hand-over that a newer one
//! replaces.

use std::sync::atomic::{AtomicBool, Ordering};

use downbeat::date;
use downbeat::prelude::*;
use downbeat::testing::ChainTest;
use serde_json::json;

const MONDAY: Date = date!("2026-11-23");

fn chains(pipeline: impl Fn(&mut Pipeline) + Send + Sync + 'static) -> ChainTest {
    let test = ChainTest::of(Definition::new("UTC").pipeline("p", pipeline)).unwrap();
    test.clock_at(MONDAY.to_datetime(time!("10:00")));
    test
}

#[task]
async fn plain(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn read_price(_run: Run) -> TaskResult<u32> {
    Ok(1)
}

#[task]
async fn store_price(_run: Run) -> TaskResult<()> {
    Ok(())
}

static LOADED: AtomicBool = AtomicBool::new(false);

fn once_loaded(date: Date) -> civil::DateTime {
    assert!(LOADED.load(Ordering::SeqCst), "not loaded");
    date.to_datetime(time!("18:00"))
}

#[test]
fn a_failing_time_function_spends_one_try_however_often_the_test_asks() {
    let test = chains(|p| {
        p.task(plain).start_by(once_loaded).retries(1).retry_on([Failure::Error]).retry_after(1.hours());
    });
    let chain = test.start(plain, MONDAY);
    for _ in 0..3 {
        assert_eq!(chain.waiting().len(), 1, "{:?}", chain.why_not(plain));
    }
    LOADED.store(true, Ordering::SeqCst);
    test.clock_at(MONDAY.to_datetime(time!("11:00")));
    assert_eq!(chain.ready(), ["plain"], "{:?}", chain.why_not(plain));
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TaskData)]
struct Named {
    name: String,
}

#[task]
async fn greets(_run: Run, _input: Named) -> TaskResult<()> {
    Ok(())
}

#[test]
#[should_panic(expected = "a start of greets with this input would be refused: unknown field(s): typo")]
fn a_start_with_a_field_the_input_type_does_not_have_is_refused() {
    let test = chains(|p| {
        p.task(greets);
    });
    test.start_with("greets", MONDAY, &json!({ "name": "a", "typo": 1 }));
}

fn waits_for_plain(p: &mut Pipeline) {
    p.task(read_price);
    p.task(plain);
    p.task(store_price).after(read_price.when_changed()).waits_for(plain.done_on_same_date());
}

// The success ends the wait there and then, though the test asks about the chain only later.
#[test]
fn a_hand_over_made_after_a_wait_ended_does_not_replace_the_run_that_waited() {
    let test = chains(waits_for_plain);
    let mut older = test.start(read_price, MONDAY);
    older.succeeds(read_price, &1);
    test.start(plain, MONDAY).succeeds(plain, &());
    test.clock_at(MONDAY.to_datetime(time!("11:00")));
    let mut newer = test.start(read_price, MONDAY);
    newer.succeeds(read_price, &2);
    assert_eq!(older.ready(), ["store_price"], "{:?}", older.why_not(store_price));
    assert_eq!(newer.ready(), ["store_price"]);
}

#[test]
fn only_the_newest_hand_over_runs_when_a_wait_ends() {
    let test = chains(waits_for_plain);
    let mut older = test.start(read_price, MONDAY);
    older.succeeds(read_price, &1);
    assert_eq!(older.waiting().len(), 1);
    let mut newer = test.start(read_price, MONDAY);
    newer.succeeds(read_price, &2);
    // Another date's hand-over is another stream.
    let mut other = test.start(read_price, date!("2026-11-24"));
    other.succeeds(read_price, &3);

    test.start(plain, MONDAY).succeeds(plain, &());
    assert_eq!(older.ready(), Vec::<&str>::new());
    let why = older.why_not(store_price).unwrap();
    assert!(why.contains("newer") || why.contains("replaced"), "{why}");
    assert_eq!(newer.ready(), ["store_price"]);
    assert_eq!(other.waiting().len(), 1);
}
