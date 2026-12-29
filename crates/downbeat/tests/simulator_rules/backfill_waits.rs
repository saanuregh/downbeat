//! A task wait in a backfill: once every unfinished run of a date's chain waits for a task and
//! nothing left can run what any of them waits for, the driver skips them all as `need_not_met`.
//! The date is then not done, so the backfill stops there unless it continues on failure. While one
//! of them can still go, or another run of the chain can still make an awaited run, the driver
//! leaves the chain alone.

use downbeat::date;
use downbeat::prelude::*;
use downbeat::rpc::types::{BackfillState, RunStatus, RunView, SkippedBecause};
use downbeat::testing::{Pause, Simulator, TaskRef};

macro_rules! dated_tasks {
    ($($name:ident),* $(,)?) => {
        $(
            #[task]
            async fn $name(_run: Run, _date: ForDate) -> TaskResult<()> {
                Ok(())
            }
        )*
    };
}

dated_tasks!(
    insert,
    never_runs,
    clear,
    clear_by_noon,
    fetch,
    load,
    report,
    gather,
    compile,
    publish,
    summary,
    collect,
    first_half,
    wrap_up,
    second_half,
    prepare,
    left,
    right,
    begin,
    front,
    back,
);

/// A Thursday; the backfills cover it and the Friday after it.
const DAY: Date = date!("2026-12-17");
const NEXT_DAY: Date = date!("2026-12-18");

fn noon(date: Date) -> civil::DateTime {
    date.to_datetime(time!("12:00"))
}

fn definition() -> Definition {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("outside", |p| {
        p.task(insert);
        p.task(never_runs);
    });
    definition = definition.pipeline("clears", |p| {
        p.task(clear).waits_for(insert.done_on_same_date());
        p.task(clear_by_noon).waits_for(insert.done_on_same_date()).start_by(noon);
    });
    // `report` waits for its sibling `load`.
    definition = definition.pipeline("siblings", |p| {
        p.task(fetch);
        p.task(load).after(fetch);
        p.task(report).after(fetch).waits_for(load.done_on_same_date());
    });
    // `summary` waits for `publish`, which `compile`, another unfinished run, makes later.
    definition = definition.pipeline("made_later", |p| {
        p.task(gather);
        p.task(compile).after(gather);
        p.task(publish).after(compile);
        p.task(summary).after(gather).waits_for(publish.done_on_same_date());
    });
    // `second_half` waits for `wrap_up`, which follows `first_half`, another waiting run.
    definition = definition.pipeline("made_by_a_waiter", |p| {
        p.task(collect);
        p.task(first_half).after(collect).waits_for(insert.done_on_same_date());
        p.task(wrap_up).after(first_half);
        p.task(second_half).after(collect).waits_for(wrap_up.done_on_same_date());
    });
    definition = definition.pipeline("one_can_go", |p| {
        p.task(prepare);
        p.task(left).after(prepare).waits_for(insert.done_on_same_date());
        p.task(right).after(prepare).waits_for(never_runs.done_on_same_date());
    });
    definition = definition.pipeline("chain_of_waits", |p| {
        p.task(begin);
        p.task(front).after(begin).waits_for(never_runs.done_on_same_date());
        p.task(back).after(begin).waits_for(front.done_on_same_date());
    });
    definition
}

fn simulator() -> Simulator {
    Simulator::stubbed(definition(), date!("2026-12-19").to_datetime(time!("08:00"))).unwrap()
}

async fn start_backfill<T: TaskRef>(sim: &mut Simulator, task: T, continue_on_failure: bool) -> i64 {
    let backfill = sim.backfill(task, DAY..=NEXT_DAY);
    let backfill = if continue_on_failure { backfill.continue_on_failure() } else { backfill };
    backfill.await.unwrap()
}

async fn until_ended(sim: &mut Simulator, backfill: i64) -> BackfillState {
    sim.advance_until(|sim| sim.backfill_state(backfill) != BackfillState::Running, 6.hours()).await;
    sim.backfill_state(backfill)
}

/// `task`'s run for `date`; panics unless there is exactly one.
fn run_of(sim: &Simulator, task: impl TaskRef, date: Date) -> RunView {
    let runs: Vec<RunView> = sim.runs_of(task).into_iter().filter(|run| run.for_date == date).collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    runs.into_iter().next().unwrap()
}

fn skipped_for(sim: &Simulator, task: impl TaskRef, date: Date, awaited: &str) -> RunView {
    let run = run_of(sim, task, date);
    assert_eq!((run.status, run.skipped_because), (RunStatus::Skipped, Some(SkippedBecause::NeedNotMet)), "{run:?}");
    assert_eq!(
        run.reason,
        format!(
            "Skipped: {awaited} has no success on record for {date}, and nothing left in this backfill will run it."
        )
    );
    run
}

fn succeeded(sim: &Simulator, task: impl TaskRef, date: Date) {
    let run = run_of(sim, task, date);
    assert_eq!((run.status, run.calls), (RunStatus::Succeeded, 1), "{}", run.reason);
}

/// Row "succeeded for that date long ago": the run goes. An entry with a `start_by` expires a past
/// date of its own backfill at its first look, before any wait, so the date is not done.
async fn awaited_succeeded_long_ago(continue_on_failure: bool) {
    let mut sim = simulator();
    for date in [DAY, NEXT_DAY] {
        sim.start(insert, ()).for_date(date).await.unwrap();
    }
    sim.run_until_idle().await;
    let backfill = start_backfill(&mut sim, clear, continue_on_failure).await;
    assert_eq!(until_ended(&mut sim, backfill).await, BackfillState::Done);
    succeeded(&sim, clear, DAY);
    succeeded(&sim, clear, NEXT_DAY);

    let backfill = start_backfill(&mut sim, clear_by_noon, continue_on_failure).await;
    assert_eq!(until_ended(&mut sim, backfill).await, BackfillState::Failed);
    assert_eq!(run_of(&sim, clear_by_noon, DAY).status, RunStatus::Expired);
    assert_eq!(sim.runs_of(clear_by_noon).len(), if continue_on_failure { 2 } else { 1 });
}

/// Rows "never ran for that date" and "started by hand after the skip": skipped at the first poll,
/// and the backfill stops there, or goes on and says how many dates are not done; the skip stands.
async fn awaited_never_ran(continue_on_failure: bool) {
    let mut sim = simulator();
    let backfill = start_backfill(&mut sim, clear, continue_on_failure).await;
    assert_eq!(until_ended(&mut sim, backfill).await, BackfillState::Failed);
    let skipped = skipped_for(&sim, clear, DAY, "insert");
    assert_eq!(skipped.calls, 0);
    let why =
        "clear skipped: insert has no success on record for 2026-12-17, and nothing left in this backfill will run it.";
    if continue_on_failure {
        skipped_for(&sim, clear, NEXT_DAY, "insert");
        let reason = format!("2 of 2 dates are not done. The first is 2026-12-17: {why}");
        assert_eq!(sim.backfill_reason(backfill), Some(reason.as_str()));
    } else {
        assert_eq!(sim.runs_of(clear).len(), 1, "it stops at the first date");
        assert_eq!(sim.backfill_reason(backfill), Some(format!("Stopped at 2026-12-17: {why}").as_str()));
    }

    sim.start(insert, ()).for_date(DAY).await.unwrap();
    sim.advance_by(1.hours()).await;
    skipped_for(&sim, clear, DAY, "insert");
}

/// Rows "a sibling made at the same moment" and "a sibling that just succeeded, the waiter not yet
/// looked at": the run waits, and goes once the sibling succeeds. Paused, the woken waiter is not
/// looked at for an hour, and the driver leaves it alone all that time.
async fn awaited_sibling(continue_on_failure: bool) {
    let mut sim = simulator();
    sim.set_duration(load, 3.minutes());
    let backfill = start_backfill(&mut sim, fetch, continue_on_failure).await;
    sim.advance_by(1.minutes()).await;
    assert_eq!(run_of(&sim, report, DAY).status, RunStatus::Queued);
    sim.pause(Pause::task(report)).unwrap();
    sim.advance_by(1.hours()).await;
    assert_eq!(run_of(&sim, load, DAY).status, RunStatus::Succeeded);
    assert_eq!(run_of(&sim, report, DAY).status, RunStatus::Queued, "met, so not skipped");
    assert_eq!(sim.backfill_state(backfill), BackfillState::Running);
    sim.resume(Pause::task(report)).unwrap();
    assert_eq!(until_ended(&mut sim, backfill).await, BackfillState::Done);
    for date in [DAY, NEXT_DAY] {
        succeeded(&sim, report, date);
    }
}

/// Row "an unfinished run in another chain": the run waits for it; when it fails, the run is stuck
/// at the next poll.
async fn awaited_running_in_another_chain(continue_on_failure: bool) {
    let mut sim = simulator();
    sim.set_duration(insert, 3.minutes());
    sim.stub(insert, |_| fail("the feed was cut off"));
    sim.start(insert, ()).for_date(DAY).await.unwrap();
    let backfill = start_backfill(&mut sim, clear, continue_on_failure).await;
    sim.advance_by(2.minutes()).await;
    assert_eq!(run_of(&sim, clear, DAY).status, RunStatus::Queued, "insert may still succeed");
    assert_eq!(until_ended(&mut sim, backfill).await, BackfillState::Failed);
    let skipped = skipped_for(&sim, clear, DAY, "insert");
    assert!(skipped.finished_at >= run_of(&sim, insert, DAY).finished_at);
}

/// Row "a waiting run of the same chain whose own wait can still be met": `right` cannot go, but
/// `left` can, so both wait; once `left` has gone, `right` is skipped.
async fn one_waiter_can_still_go(continue_on_failure: bool) {
    let mut sim = simulator();
    sim.set_duration(insert, 3.minutes());
    sim.start(insert, ()).for_date(DAY).await.unwrap();
    let backfill = start_backfill(&mut sim, prepare, continue_on_failure).await;
    sim.advance_by(2.minutes()).await;
    assert_eq!(run_of(&sim, right, DAY).status, RunStatus::Queued, "left can still go");
    assert_eq!(until_ended(&mut sim, backfill).await, BackfillState::Failed);
    let left_done = run_of(&sim, left, DAY);
    assert_eq!(left_done.status, RunStatus::Succeeded);
    let skipped = skipped_for(&sim, right, DAY, "never_runs");
    assert!(skipped.finished_at >= left_done.finished_at);
}

/// Row "a chain of waits whose first link never ran": both are stuck, and skipped at one poll.
async fn chain_of_waits_never_started(continue_on_failure: bool) {
    let mut sim = simulator();
    let backfill = start_backfill(&mut sim, begin, continue_on_failure).await;
    assert_eq!(until_ended(&mut sim, backfill).await, BackfillState::Failed);
    for date in [DAY, NEXT_DAY] {
        let first = skipped_for(&sim, front, date, "never_runs");
        let second = skipped_for(&sim, back, date, "front");
        assert_eq!(first.finished_at, second.finished_at);
    }
}

#[tokio::test]
async fn a_backfill_skips_a_wait_nothing_can_meet() {
    for continue_on_failure in [false, true] {
        awaited_succeeded_long_ago(continue_on_failure).await;
        awaited_never_ran(continue_on_failure).await;
    }
    awaited_sibling(false).await;
    awaited_running_in_another_chain(false).await;
    one_waiter_can_still_go(false).await;
    chain_of_waits_never_started(true).await;
}

/// The two chains earlier forms of the rule got wrong: the awaited run made later by another
/// unfinished run of the chain, and made by what follows another waiting run that can still go.
#[tokio::test]
async fn a_backfill_keeps_a_waiter_whose_awaited_run_is_still_to_be_made() {
    let mut sim = simulator();
    sim.set_duration(compile, 3.minutes());
    let backfill = start_backfill(&mut sim, gather, false).await;
    assert_eq!(until_ended(&mut sim, backfill).await, BackfillState::Done);
    for date in [DAY, NEXT_DAY] {
        succeeded(&sim, publish, date);
        succeeded(&sim, summary, date);
    }

    let mut sim = simulator();
    sim.set_duration(insert, 3.minutes());
    for date in [DAY, NEXT_DAY] {
        sim.start(insert, ()).for_date(date).await.unwrap();
    }
    let backfill = start_backfill(&mut sim, collect, false).await;
    sim.advance_by(2.minutes()).await;
    assert_eq!(run_of(&sim, second_half, DAY).status, RunStatus::Queued, "first_half can still go");
    assert_eq!(until_ended(&mut sim, backfill).await, BackfillState::Done);
    for date in [DAY, NEXT_DAY] {
        succeeded(&sim, wrap_up, date);
        succeeded(&sim, second_half, date);
    }
}
