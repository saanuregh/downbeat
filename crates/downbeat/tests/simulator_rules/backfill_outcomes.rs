//! How a backfill ends: `done` only when every date it went through is done, and one event says how
//! it came out. A follower whose latest start had passed for the date is skipped as `too_late`,
//! which leaves the date done. A task that runs first on a date counts as the rest of the date does.

use downbeat::date;
use downbeat::prelude::*;
use downbeat::rpc::types::{BackfillState, RunStatus, SkippedBecause};
use downbeat::testing::{Simulator, TaskRef};

#[task]
async fn archive(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn load(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

/// Worth writing until the next morning.
#[task]
async fn summarise(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn minutes(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

/// Waits for `minutes`.
#[task]
async fn chart(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

fn next_morning(date: Date) -> civil::DateTime {
    date.tomorrow().expect("a valid date").to_datetime(time!("06:00"))
}

fn definition() -> Definition {
    Definition::new("UTC").pipeline("files", |p| {
        p.task(archive);
        p.task(load).after(archive);
        p.task(summarise).after(load).start_by(next_morning);
    })
}

const FIRST: Date = date!("2026-12-14");
const LAST: Date = date!("2026-12-18");

/// On the last date's evening, so only its `summarise` can still start.
fn simulator() -> Simulator {
    Simulator::stubbed(definition(), LAST.to_datetime(time!("20:00"))).unwrap()
}

async fn until_ended(sim: &mut Simulator, backfill: i64) -> (BackfillState, String) {
    sim.advance_until(|sim| sim.backfill_state(backfill) != BackfillState::Running, 6.hours()).await;
    (sim.backfill_state(backfill), sim.backfill_reason(backfill).unwrap_or_default().to_owned())
}

fn statuses(sim: &Simulator, task: impl TaskRef) -> Vec<(RunStatus, Option<SkippedBecause>)> {
    sim.runs_of(task).iter().map(|run| (run.status, run.skipped_because)).collect()
}

#[tokio::test]
async fn a_follower_too_late_for_an_old_date_is_skipped_without_an_alert() {
    let mut sim = simulator();
    let backfill = sim.backfill(archive, FIRST..=LAST).await.unwrap();
    assert_eq!(until_ended(&mut sim, backfill).await, (BackfillState::Done, "Every date is done.".to_owned()));
    let too_late = (RunStatus::Skipped, Some(SkippedBecause::TooLate));
    assert_eq!(statuses(&sim, summarise), [too_late, too_late, too_late, too_late, (RunStatus::Succeeded, None)]);
    let first = &sim.runs_of(summarise)[0];
    assert_eq!(
        first.reason,
        "Skipped: too late for 2026-12-14 when this backfill reached it; its latest start was 2026-12-15 06:00 \
         (next_morning)."
    );
    assert!(!sim.events().iter().any(|event| event.event.needs_attention()), "{:?}", sim.events());

    // Outside a backfill, a follower that comes too late missed its time, which someone should know.
    sim.start(archive, ()).for_date(FIRST).await.unwrap();
    sim.run_until_idle().await;
    let last = sim.runs_of(summarise).pop().unwrap();
    assert!(last.status == RunStatus::Expired && last.needs_attention(), "{last:?}");
}

#[tokio::test]
async fn a_backfill_that_continues_on_failure_says_how_many_dates_are_not_done() {
    let mut sim = simulator();
    let bad = [date!("2026-12-15"), date!("2026-12-17")];
    sim.stub(load, move |run| if bad.contains(&run.for_date) { fail_without_retry("no rows") } else { Ok(()) });
    let backfill = sim.backfill(archive, FIRST..=LAST).continue_on_failure().await.unwrap();
    let reason = "2 of 5 dates are not done. The first is 2026-12-15: load failed: no rows.";
    assert_eq!(until_ended(&mut sim, backfill).await, (BackfillState::Failed, reason.to_owned()));
    let told: Vec<&Event> = sim
        .events()
        .iter()
        .map(|event| &event.event)
        .filter(|event| matches!(event, Event::BackfillEnded { .. }))
        .collect();
    let [ended] = told.as_slice() else { panic!("one event for its end: {told:?}") };
    assert!(ended.needs_attention());
    assert_eq!(ended.summary(), format!("Backfill {backfill} of archive, 2026-12-14 to 2026-12-18: {reason}"));

    // Only the first date's failure is left when it stops there.
    let stopping = sim.backfill(archive, FIRST..=LAST).await.unwrap();
    let reason = "Stopped at 2026-12-15: load failed: no rows.";
    assert_eq!(until_ended(&mut sim, stopping).await, (BackfillState::Failed, reason.to_owned()));
}

#[tokio::test]
async fn a_date_whose_first_task_fails_is_not_done_and_still_runs_the_rest_when_it_goes_on() {
    let definition = || {
        definition().pipeline("minutes", |p| {
            p.task(minutes);
            p.task(chart).after(archive).waits_for(minutes.done_on_same_date());
        })
    };
    let mut sim = Simulator::stubbed(definition(), LAST.to_datetime(time!("20:00"))).unwrap();
    let bad = date!("2026-12-15");
    sim.stub(minutes, move |run| if run.for_date == bad { fail_without_retry("no file") } else { Ok(()) });
    let backfill = sim.backfill(archive, FIRST..=LAST).run_first(minutes).continue_on_failure().await.unwrap();
    let reason = "1 of 5 dates is not done. It is 2026-12-15: minutes failed: no file.";
    assert_eq!(until_ended(&mut sim, backfill).await, (BackfillState::Failed, reason.to_owned()));
    assert_eq!(statuses(&sim, archive), [(RunStatus::Succeeded, None); 5], "the date goes on to its own task");
    let blocked = (RunStatus::Skipped, Some(SkippedBecause::NeedNotMet));
    let ran = (RunStatus::Succeeded, None);
    assert_eq!(statuses(&sim, chart), [ran, blocked, ran, ran, ran], "which cannot do without it");

    // Fixed, and asked for again: only the date it is missing runs it.
    sim.stub_ok(minutes, ());
    let again = sim.backfill(archive, FIRST..=LAST).run_first(minutes).await.unwrap();
    assert_eq!(until_ended(&mut sim, again).await.0, BackfillState::Done);
    assert_eq!(statuses(&sim, minutes).len(), 6, "five, then the one that had failed");
}

#[tokio::test]
async fn a_backfill_waits_for_an_earlier_date_that_was_set_going_again() {
    let definition = || {
        Definition::new("UTC").pipeline("files", |p| {
            p.task(archive);
            p.task(load).after(archive);
            p.task(chart).after(load);
        })
    };
    let mut sim = Simulator::stubbed(definition(), LAST.to_datetime(time!("20:00"))).unwrap();
    sim.stub(load, |run| if run.for_date == FIRST { fail_without_retry("no rows") } else { Ok(()) });
    sim.stub(chart, |run| if run.for_date == FIRST { fail_without_retry("no room") } else { Ok(()) });
    sim.set_duration(archive, 1.minutes());
    sim.set_duration_fn(chart, |run| if run.for_date == FIRST { 4.minutes() } else { 1.seconds() });
    let third = date!("2026-12-16");
    let backfill = sim.backfill(archive, FIRST..=third).continue_on_failure().await.unwrap();
    sim.advance_until(|sim| sim.runs_of(archive).len() == 2, 1.hours()).await;
    let failed = sim.runs_of(load)[0].run_id;
    sim.mark_succeeded(failed, ()).unwrap();
    sim.advance_by(2.minutes()).await;
    assert_eq!((statuses(&sim, chart).len(), sim.runs_of(archive).len()), (2, 2), "the third date waits for the first");
    let reason = "1 of 3 dates is not done. It is 2026-12-14: chart failed: no room.";
    assert_eq!(until_ended(&mut sim, backfill).await, (BackfillState::Failed, reason.to_owned()));
}

/// `chart` waits for `load`, which a mark made in the older chain, and `load` for a task nothing runs.
#[tokio::test]
async fn runs_that_wait_for_each_other_across_a_dates_chains_are_skipped_together() {
    let definition = || {
        Definition::new("UTC").pipeline("files", |p| {
            p.task(summarise);
            p.task(minutes);
            p.task(load).after(minutes).waits_for(summarise.done_on_same_date());
            p.task(archive);
            p.task(chart).after(archive).waits_for(load.done_on_same_date());
        })
    };
    let mut sim = Simulator::stubbed(definition(), LAST.to_datetime(time!("20:00"))).unwrap();
    sim.stub(minutes, |_| fail_without_retry("no file"));
    sim.set_duration(archive, 1.minutes());
    let backfill = sim.backfill(archive, FIRST..=FIRST).run_first(minutes).continue_on_failure().await.unwrap();
    sim.advance_until(|sim| sim.runs_of(archive).len() == 1, 1.hours()).await;
    let failed = sim.runs_of(minutes)[0].run_id;
    sim.mark_succeeded(failed, ()).unwrap();
    assert_eq!(until_ended(&mut sim, backfill).await.0, BackfillState::Failed);
    let blocked = [(RunStatus::Skipped, Some(SkippedBecause::NeedNotMet))];
    assert_eq!((statuses(&sim, load), statuses(&sim, chart)), (blocked.to_vec(), blocked.to_vec()));
}

#[tokio::test]
async fn a_backfill_of_what_is_missing_runs_only_those_dates() {
    let mut sim = simulator();
    // A success from before does not hide that the latest run of a date failed.
    let before = sim.backfill(archive, FIRST..=LAST).await.unwrap();
    assert_eq!(until_ended(&mut sim, before).await.0, BackfillState::Done);
    let bad = [date!("2026-12-15"), date!("2026-12-17")];
    sim.stub(load, move |run| if bad.contains(&run.for_date) { fail_without_retry("no rows") } else { Ok(()) });
    let backfill = sim.backfill(archive, FIRST..=LAST).continue_on_failure().await.unwrap();
    assert_eq!(until_ended(&mut sim, backfill).await.0, BackfillState::Failed);

    sim.stub_ok(load, ());
    let missing = sim.backfill(archive, FIRST..=LAST).only_missing().await.unwrap();
    assert_eq!(until_ended(&mut sim, missing).await, (BackfillState::Done, "Every date is done.".to_owned()));
    let dates: Vec<Date> = sim.runs_of(archive).iter().skip(10).map(|run| run.for_date).collect();
    assert_eq!(dates, bad, "a date whose follower was too late has nothing missing");

    let nothing = sim.backfill(archive, FIRST..=LAST).only_missing().await.unwrap();
    let reason = "No date in the range had to run.".to_owned();
    assert_eq!(until_ended(&mut sim, nothing).await, (BackfillState::Done, reason.clone()));

    // Without its conditions, a follower that was too late has something to do.
    let ran = statuses(&sim, summarise).len();
    sim.stub(summarise, |_| skip("nothing to say"));
    let anyway = sim.backfill(archive, FIRST..=LAST).only_missing().ignore_conditions_of(summarise).await.unwrap();
    assert_eq!(until_ended(&mut sim, anyway).await.0, BackfillState::Done);
    let skipped = (RunStatus::Skipped, Some(SkippedBecause::TaskSkipped));
    assert_eq!(statuses(&sim, summarise)[ran..], [skipped; 4], "all but the last date");
    // What it says itself is not a condition to go without.
    let again = sim.backfill(archive, FIRST..=LAST).only_missing().ignore_conditions_of(summarise).await.unwrap();
    assert_eq!(until_ended(&mut sim, again).await, (BackfillState::Done, reason));
}
