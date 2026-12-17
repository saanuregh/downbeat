//! The simulator decides as the engine does where its own copies of the engine's rules used to
//! differ: when a run's `start_within` runs out and what it says, a `done_within` need at its
//! boundary, a start that waits until a time, a schedule whose rule cannot read a later date,
//! which successes keep a task from being overdue, and how a not-ready call ends by the task's
//! `if_not_ready_wait` and `ready_by`.

use downbeat::prelude::*;
use downbeat::rpc::types::{FailedBecause, QueuedBecause, RunStatus};
use downbeat::testing::{Pause, SimNoRunBecause, Simulator};
use downbeat::{Event, NotReadyWait, date};

#[task]
async fn waits_for_a_worker(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn kept_up(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn needs_it_done(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn every_ten_minutes(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn fetch_published_file(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn fetch_twice_an_evening(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

/// The time from which a missing file is a failure.
fn half_past_eight(date: Date) -> civil::DateTime {
    date.to_datetime(time!("20:30"))
}

/// A calendar loaded until the Tuesday: it cannot read the Wednesday or later.
fn loaded_until_tuesday(date: Date) -> bool {
    assert!(date < date!("2026-11-25"), "{date} is not loaded yet");
    true
}

/// The tasks, with `every_ten_minutes`'s schedule only when asked for, so the other tests do not
/// call its failing rule.
fn definition_with(schedule: bool) -> Definition {
    let mut definition = Definition::without_state("UTC");
    definition.pipeline("rules", move |p| {
        p.task(waits_for_a_worker).start_within(10.minutes());
        p.task(kept_up).expect_success_every(1.hours());
        p.task(needs_it_done).needs(kept_up.done_within(1.hours()));
        p.task(fetch_published_file)
            .if_not_ready_wait(NotReadyWait::NextScheduledTime)
            .ready_by(half_past_eight)
            .schedule(daily_at(time!("18:35")).named("evening").start_within(1.hours()));
        p.task(fetch_twice_an_evening)
            .if_not_ready_wait(NotReadyWait::NextScheduledTime)
            .schedule(daily_at([time!("18:35"), time!("19:05")]).named("twice_an_evening").start_within(1.hours()));
        let ten_minutes = p.task(every_ten_minutes);
        if schedule {
            ten_minutes.schedule(every(10.minutes()).named("ten_minutes").on(loaded_until_tuesday));
        }
    });
    definition
}

fn definition() -> Definition {
    definition_with(false)
}

fn monday_at(time: civil::Time) -> civil::DateTime {
    date!("2026-11-23").to_datetime(time)
}

#[tokio::test]
async fn a_run_expires_at_its_start_within_with_the_engine_s_reason() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("09:00"))).unwrap();
    sim.set_workers_online(false);
    let run = sim.start(waits_for_a_worker, ()).send().unwrap().run_id();

    sim.advance_to(monday_at(time!("09:09"))).await;
    assert_eq!(sim.run(run).unwrap().status, RunStatus::Queued);
    sim.advance_by(1.minutes()).await;
    let expired = sim.run(run).unwrap();
    assert_eq!(expired.status, RunStatus::Expired);
    assert_eq!(
        expired.reason.as_deref(),
        Some("Expired: due at 09:00, not started by 09:10 (no worker started it in time).")
    );
}

#[tokio::test]
async fn a_start_that_waits_until_a_time_has_no_queued_reason() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("09:00"))).unwrap();
    let run = sim.start(waits_for_a_worker, ()).wait_until(monday_at(time!("09:05"))).send().unwrap().run_id();
    let queued = sim.run(run).unwrap();
    assert_eq!(queued.queued_because, Some(QueuedBecause::ScheduledLater));
    assert_eq!(queued.reason, None);
}

#[tokio::test]
async fn a_success_exactly_done_within_ago_does_not_meet_the_need() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("09:00"))).unwrap();
    sim.start(kept_up, ()).send().unwrap();
    sim.advance_to(monday_at(time!("10:00"))).await;
    let run = sim.start(needs_it_done, ()).send().unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(run).unwrap().status, RunStatus::Skipped, "{:?}", sim.run(run).unwrap().reason);
}

#[tokio::test]
async fn a_backfill_success_does_not_keep_a_task_from_being_overdue() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("09:00"))).unwrap();
    sim.start(kept_up, ()).send().unwrap();
    sim.advance_to(monday_at(time!("10:30"))).await;
    assert!(sim.is_overdue(kept_up));

    sim.backfill(kept_up, date!("2026-11-01")..=date!("2026-11-01")).send().unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.runs_of(kept_up).last().unwrap().status, RunStatus::Succeeded);
    assert!(sim.is_overdue(kept_up), "a backfill fills in the past; it does not keep the task up to date");
}

#[tokio::test]
async fn a_rule_that_cannot_read_a_later_date_still_makes_each_run_due_once() {
    let mut sim = Simulator::stubbed(definition_with(true), monday_at(time!("08:55"))).unwrap();
    sim.advance_to(monday_at(time!("09:12"))).await;
    let due: Vec<_> = sim.runs_of(every_ten_minutes).iter().map(|run| run.due_at).collect();
    let at = |time| downbeat::jiff::tz::TimeZone::UTC.to_timestamp(monday_at(time)).unwrap();
    assert_eq!(due, [at(time!("09:00")), at(time!("09:10"))], "each occurrence makes one run");
    assert!(sim.events().iter().any(|event| matches!(&event.event, Event::ScheduleFailed { error, .. }
        if error.contains("is not loaded yet"))));
}

#[tokio::test]
async fn occurrences_paused_while_the_next_time_cannot_be_read_never_run_later() {
    let mut sim = Simulator::stubbed(definition_with(true), monday_at(time!("08:55"))).unwrap();
    sim.pause(Pause::schedule("ten_minutes")).unwrap();
    sim.advance_to(monday_at(time!("09:12"))).await;
    sim.resume(Pause::schedule("ten_minutes")).unwrap();
    sim.advance_to(monday_at(time!("09:15"))).await;
    assert!(sim.runs_of(every_ten_minutes).is_empty(), "a pause skips its occurrences for good");
}

/// A simulator whose `fetch_published_file` always finds its file missing.
fn with_the_file_missing(at: civil::Time) -> Simulator {
    let mut sim = Simulator::stubbed(definition(), monday_at(at)).unwrap();
    sim.stub(fetch_published_file, |_| not_ready("file not posted"));
    sim
}

#[tokio::test]
async fn a_scheduled_not_ready_run_waits_for_the_next_scheduled_time_and_expires_at_its_expiry() {
    let mut sim = with_the_file_missing(time!("18:30"));
    sim.advance_to(monday_at(time!("19:34"))).await;
    let parked = &sim.runs_of(fetch_published_file)[0];
    assert_eq!((parked.status, parked.calls), (RunStatus::Queued, 1), "not called again before its expiry");
    assert_eq!(parked.queued_because, Some(QueuedBecause::NotReady));
    assert_eq!(parked.run_at, parked.expires_at);
    assert_eq!(
        parked.reason.as_deref(),
        Some("Not ready, checked again at the next scheduled time; fails from 20:30: file not posted.")
    );

    sim.advance_by(1.minutes()).await;
    let expired = &sim.runs_of(fetch_published_file)[0];
    assert_eq!((expired.status, expired.calls), (RunStatus::Expired, 1));
    assert_eq!(expired.finished_at, Some(expired.expires_at));
}

#[tokio::test]
async fn a_not_ready_call_begun_from_ready_by_fails_and_one_begun_before_waits() {
    let mut sim = with_the_file_missing(time!("20:26"));
    sim.pause(Pause::schedule("evening")).unwrap();
    sim.set_duration(fetch_published_file, 2.minutes());
    let run = sim.start(fetch_published_file, ()).for_date(date!("2026-11-23")).send().unwrap().run_id();

    // A person's start waits the default minute between calls: 20:26, 20:29 (ending at 20:31, after
    // the cut-off, yet begun before it), then 20:32, which fails.
    sim.advance_to(monday_at(time!("20:31"))).await;
    let waiting = sim.run(run).unwrap();
    assert_eq!((waiting.status, waiting.calls), (RunStatus::Queued, 2));
    assert_eq!(waiting.queued_because, Some(QueuedBecause::NotReady));
    assert!(waiting.run_at < waiting.expires_at, "a run a person started never parks");

    sim.advance_to(monday_at(time!("20:35"))).await;
    let failed = sim.run(run).unwrap();
    assert_eq!((failed.status, failed.calls), (RunStatus::Failed, 3));
    assert_eq!(failed.failed_because, Some(FailedBecause::NotReady));
    assert_eq!(failed.reason.as_deref(), Some("Still not ready at 20:30: file not posted."));
}

#[tokio::test]
async fn a_run_that_ignores_conditions_never_fails_by_ready_by() {
    let mut sim = with_the_file_missing(time!("20:40"));
    sim.pause(Pause::schedule("evening")).unwrap();
    let run =
        sim.start(fetch_published_file, ()).for_date(date!("2026-11-23")).ignore_conditions().send().unwrap().run_id();
    sim.advance_to(monday_at(time!("20:45"))).await;
    let waiting = sim.run(run).unwrap();
    assert_eq!(waiting.status, RunStatus::Queued);
    assert_eq!(waiting.queued_because, Some(QueuedBecause::NotReady));
    assert!(waiting.calls > 1);
}

#[tokio::test]
async fn the_next_scheduled_time_wakes_a_parked_run_which_then_succeeds() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("18:30"))).unwrap();
    let mut calls = 0;
    sim.stub(fetch_twice_an_evening, move |_| {
        calls += 1;
        if calls == 1 { not_ready("file not posted") } else { Ok(()) }
    });
    sim.advance_to(monday_at(time!("19:00"))).await;
    let parked = &sim.runs_of(fetch_twice_an_evening)[0];
    assert_eq!((parked.status, parked.calls, parked.run_at), (RunStatus::Queued, 1, parked.expires_at));
    let run = parked.run_id;

    sim.advance_to(monday_at(time!("19:10"))).await;
    let runs = sim.runs_of(fetch_twice_an_evening);
    assert_eq!(runs.len(), 1, "the 19:05 time made no run of its own: {}", sim.timeline());
    assert_eq!((runs[0].status, runs[0].calls), (RunStatus::Succeeded, 2));
    let joined: Vec<_> =
        sim.no_runs().iter().map(|no_run| (no_run.schedule.as_str(), no_run.run_id, no_run.because)).collect();
    assert_eq!(joined, [("twice_an_evening", run, SimNoRunBecause::Joined)]);
}
