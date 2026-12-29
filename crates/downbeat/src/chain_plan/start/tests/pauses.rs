//! What a pause of a task, its queue or everything holds of a chain. A [`Case`] has the same pauses in the
//! simulator; [`rows_until`] only plans, for pauses that end by themselves.

use std::collections::HashMap;

use super::*;
use crate::reasons::{held_up, own_run_depends_on};
use crate::rpc::types::ActivePause;
use crate::task::Queue;
use crate::zone::IanaZone;

fn paused(definition: fn() -> Definition, pause: Pause) -> Case {
    Case { pauses: vec![pause], ..Case::new(definition) }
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

/// The rows of a start of `archive` due at `due`, with these pauses, each until its time.
fn rows_until(
    definition: fn() -> Definition,
    pauses: &[(Pause, Option<&str>)],
    due: &str,
) -> (Vec<StartRow>, IanaZone) {
    let registry = Arc::new(Registry::build(definition()).unwrap());
    let zone = registry.zone.clone();
    let options = StartRequest::default();
    let start = StartOf { registry, task: archive::NAME, input: Value::Null, options, schedule: None };
    let tasks = Wanted::of(&start.route().unwrap(), false).unwrap().tasks;
    let mut held: HashMap<&'static str, Vec<ActivePause>> = HashMap::new();
    for (pause, until) in pauses {
        for (task, mut by) in held_by(std::slice::from_ref(pause), &tasks) {
            by[0].pause.until = until.map(|until| until.parse().unwrap());
            held.entry(task).or_default().append(&mut by);
        }
    }
    let rows = start.rows(&Facts { paused: held, ..Facts::default() }, DAY, due.parse().unwrap()).unwrap();
    (rows, zone)
}

/// The pause of everything is over once the first run goes on, and the task's own is not.
#[tokio::test]
async fn a_task_paused_itself_is_held_after_a_pause_of_everything() {
    let both = Case { pauses: vec![Pause::All, task("load")], ..Case::new(held) };
    let (own, after) = both.says().await;
    assert!(own.unwrap().starts_with("Everything is paused by ops "));
    let own_pause = "load may be held: it is paused by ops until resumed (disk full); its run expires if held for 6h.";
    assert_eq!(after[..2], [own_pause, "cache may run: follows load."]);

    // Of two that hold one run, the one that lasts longer is named.
    let until = Some("2026-12-29T14:00:00Z");
    let (rows, zone) = rows_until(held, &[(Pause::All, until), (task("archive"), None)], "2026-12-29T12:00:00Z");
    let held = "Would be held: it is paused by ops until resumed (disk full); its run expires if held for 1d.";
    assert_eq!(own_run_depends_on(&rows[0], DAY, &zone).as_deref(), Some(held));
}

#[test]
fn a_pause_is_over_once_one_that_lasts_longer_has_held_a_run_before() {
    let load_after = |archive_until: Option<&str>, load_until: Option<&str>| {
        let pauses = [(task("archive"), archive_until), (task("load"), load_until)];
        let (rows, zone) = rows_until(held, &pauses, "2026-12-29T12:00:00Z");
        would_follow(&rows[1..], DAY, &zone).remove(0)
    };
    let (two, four) = (Some("2026-12-29T14:00:00Z"), Some("2026-12-29T16:00:00Z"));
    assert_eq!(load_after(four, two), "load may run: follows archive.");
    for (archive_until, load_until) in [(two, four), (None, two), (two, None), (None, None)] {
        let said = load_after(archive_until, load_until);
        assert!(said.starts_with("load may be held: it is paused by ops until "), "{said}");
    }
}

/// The end of a pause and a deadline beside it are in one time zone.
#[test]
fn the_times_of_a_held_run_are_in_the_product_s_zone() {
    let definition = || {
        Definition::new("Asia/Kolkata").pipeline("zone", |p| {
            p.task(minutes);
            p.task(archive).start_by(tonight);
            p.task(other).after(archive).waits_for(minutes.done_on_same_date()).start_by(tonight);
            p.task(series).after(archive).needs(minutes.done_on_same_date());
        })
    };
    let until = Some("2026-12-29T16:00:00Z");
    let due = "2026-12-29T08:00:00Z";
    let (rows, zone) = rows_until(definition, &[(task("archive"), until)], due);
    let held = "Would be held: it is paused by ops until 2026-12-29 21:30 (disk full); its run expires if held until \
                2026-12-29 20:00 (tonight).";
    assert_eq!(own_run_depends_on(&rows[0], DAY, &zone).as_deref(), Some(held));

    let (rows, _) = rows_until(definition, &[(task("other"), until), (task("series"), until)], due);
    let ends = "Not while it is paused by ops until 2026-12-29 21:30 (disk full)";
    for row in &rows[1..] {
        let (panel, why) = (held_up(row, DAY, &zone).unwrap().why, start_why(row, DAY, &zone).unwrap());
        assert!(panel.starts_with(ends) && why.starts_with(ends), "{panel}\n{why}");
    }
}

#[test]
fn a_pause_that_is_over_when_the_start_is_due_holds_nothing() {
    let until = Some("2026-12-29T14:00:00Z");
    let own = |due: &str| {
        let (rows, zone) = rows_until(held, &[(Pause::All, until)], due);
        (rows[0].verdict.clone(), own_run_depends_on(&rows[0], DAY, &zone))
    };
    assert_eq!(own("2026-12-29T14:00:00Z"), (Verdict::Runs, None));
    let held = "Would be held: everything is paused by ops until 2026-12-29 14:00 (disk full); its run expires if \
                held for 1d.";
    assert_eq!(own("2026-12-29T13:59:00Z").1.as_deref(), Some(held));
}
