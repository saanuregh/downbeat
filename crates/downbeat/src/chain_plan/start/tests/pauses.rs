//! What a pause of a task, its queue or everything holds of a chain, each case with the same pause in the
//! simulator, which nobody lifts.

use super::*;
use crate::chain_plan::facts::held_by;
use crate::reasons::own_run_depends_on;
use crate::task::Queue;

fn paused(definition: fn() -> Definition, pause: Pause) -> Case {
    Case { pause: Some(pause), ..Case::new(definition) }
}

fn task(name: &str) -> Pause {
    Pause::Task(name.to_owned())
}

const SLOW: Queue = Queue::named("slow");

fn held() -> Definition {
    Definition::new("UTC").pipeline("held", |p| {
        p.task(minutes);
        p.task(archive);
        p.task(load).after(archive).queue(SLOW).start_within(6.hours());
        p.task(cache).after(load).queue(SLOW);
        p.task(series).after(archive).needs(minutes.done_on_same_date());
        p.task(other).after(archive).waits_for(minutes.done_on_same_date());
    })
}

#[tokio::test]
async fn a_pause_of_a_task_holds_its_run_whatever_it_lacks() {
    let said = paused(held, task("load")).says_after().await;
    let held_load =
        "load would be held: it is paused by ops until resumed (disk full); its run expires if held for 6h.";
    assert_eq!(said[..2], [held_load, "cache may run: follows load."]);

    // What it lacks now may be there once it is resumed.
    let lacks = "minutes has no success on record for 2026-12-09";
    let said = paused(held, task("other")).says_after().await;
    let may_wait = format!(
        "other may wait for minutes. Not while it is paused by ops until resumed (disk full). {lacks}, and nothing is \
         running it. Once it succeeds, other goes on by itself. Otherwise it expires after 1d, with an alert."
    );
    assert!(said.contains(&may_wait), "{said:?}");
    let said = paused(held, task("series")).says_after().await;
    let may_be_skipped = format!(
        "series may be skipped, as it needs minutes. Not while it is paused by ops until resumed (disk full). {lacks}. \
         series is skipped unless it has one by then."
    );
    assert!(said.contains(&may_be_skipped), "{said:?}");
}

/// A run is made once those before it have succeeded, and so once the pause that held them is over.
#[tokio::test]
async fn a_pause_of_a_queue_or_of_everything_holds_only_the_first_run_it_comes_to() {
    let said = paused(held, Pause::Queue("slow".to_owned())).says_after().await;
    let held_load =
        "load would be held: queue slow is paused by ops until resumed (disk full); its run expires if held for 6h.";
    assert_eq!(said[..2], [held_load, "cache may run: follows load."]);

    let (own, after) = paused(held, Pause::All).says().await;
    let everything = "Everything is paused by ops until resumed (disk full); its run expires if held for 1d";
    assert_eq!(own.as_deref(), Some(everything));
    assert_eq!(after[..2], ["load may run: follows archive.", "cache may run: follows load."]);
    // Two runs made at once are both held.
    let beside = || {
        Definition::new("UTC").pipeline("beside", |p| {
            p.task(archive);
            p.task(load).after(archive).queue(SLOW);
            p.task(cache).after(archive).queue(SLOW);
        })
    };
    let said = paused(beside, Pause::Queue("slow".to_owned())).says_after().await;
    assert!(said.iter().all(|line| line.contains(" would be held: queue slow is paused by ops ")), "{said:?}");
}

#[tokio::test]
async fn a_held_run_expires_by_its_deadline_when_that_comes_first() {
    let definition = || {
        Definition::new("UTC").pipeline("deadline", |p| {
            p.task(archive);
            p.task(load).after(archive).start_by(tonight);
        })
    };
    let said = paused(definition, task("load")).says_after().await;
    let expected = "load would be held: it is paused by ops until resumed (disk full); its run expires if held until \
                    2026-12-29 20:00 (tonight).";
    assert_eq!(said, [expected]);
}

/// A task before it may not run, so its run may never be made.
#[tokio::test]
async fn a_task_that_may_not_be_reached_may_be_held() {
    let definition = || {
        Definition::new("UTC").pipeline("unsure", |p| {
            p.task(archive);
            p.task(load).after(archive.when(many_rows).with_input(()));
            p.task(cache).after(load);
        })
    };
    let said = paused(definition, task("cache")).says_after().await;
    assert!(said[1].starts_with("cache may be held: it is paused by ops until resumed "), "{said:?}");
    // The rule is asked only once its own run is resumed.
    let said = paused(definition, task("load")).says_after().await;
    assert!(said[0].starts_with("load would be held: "), "{said:?}");
}

/// The end of a pause and a deadline in one sentence are in one time zone.
#[test]
fn the_times_of_a_held_run_are_in_the_product_s_zone() {
    let definition = Definition::new("Asia/Kolkata").pipeline("zone", |p| {
        p.task(archive).start_by(tonight);
    });
    let registry = Arc::new(Registry::build(definition).unwrap());
    let zone = registry.zone.clone();
    let mut paused = held_by(&task("archive"), &[(archive::NAME, Queue::DEFAULT)]);
    for by in paused.values_mut() {
        by.pause.until = Some("2026-12-29T16:00:00Z".parse().unwrap());
    }
    let options = StartRequest::default();
    let start = StartOf { registry, task: archive::NAME, input: Value::Null, options, schedule: None };
    let facts = Facts { paused, ..Facts::default() };
    let own = start.rows(&facts, DAY, "2026-12-29T08:00:00Z".parse().unwrap()).unwrap().remove(0);
    let held = "Would be held: it is paused by ops until 2026-12-29 21:30 (disk full); its run expires if held until \
                2026-12-29 20:00 (tonight).";
    assert_eq!(own_run_depends_on(&own, DAY, &zone).as_deref(), Some(held));
}

#[test]
fn a_pause_that_is_over_when_the_start_is_due_holds_nothing() {
    let registry = Arc::new(Registry::build(held()).unwrap());
    let zone = registry.zone.clone();
    let start =
        StartOf { registry, task: archive::NAME, input: Value::Null, options: StartRequest::default(), schedule: None };
    let mut paused = held_by(&Pause::All, &[(archive::NAME, Queue::DEFAULT)]);
    let until: Timestamp = "2026-12-29T14:00:00Z".parse().unwrap();
    for by in paused.values_mut() {
        by.pause.until = Some(until);
    }
    let facts = Facts { paused, ..Facts::default() };
    let own = |due: &str| start.rows(&facts, DAY, due.parse().unwrap()).unwrap().remove(0);
    assert_eq!(own("2026-12-29T14:00:00Z").verdict, Verdict::Runs);
    let held = "Would be held: everything is paused by ops until 2026-12-29 14:00 (disk full); its run expires if \
                held for 1d.";
    assert_eq!(own_run_depends_on(&own("2026-12-29T13:59:00Z"), DAY, &zone).as_deref(), Some(held));
}
