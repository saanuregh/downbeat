//! The simulator decides as the engine does where its own copies of the engine's rules used to
//! differ: when a run's `start_within` runs out and what it says, a `done_within` need at its
//! boundary, a start that waits until a time, a schedule whose rule cannot read a later date, a
//! date rule that fails while a run is prepared, which successes keep a task from being overdue,
//! and how a not-ready call ends by the task's `if_not_ready_wait` and `ready_by`: which runs wait
//! for the next scheduled time. A task wait's
//! rules are in `task_waits`, the newest hand-over's in `hand_overs`, and a backfill's in
//! `backfill_waits` and `backfill_outcomes`.

use std::future::IntoFuture;
use std::sync::{Arc, Mutex};

use downbeat::jiff::tz::TimeZone;
use downbeat::prelude::*;
use downbeat::rpc::types::{FailedBecause, QueuedBecause, RunStatus};
use downbeat::testing::{Pause, SimNoRunBecause, Simulator};
use downbeat::{Event, date};

#[path = "simulator_rules/backfill_outcomes.rs"]
mod backfill_outcomes;
#[path = "simulator_rules/backfill_waits.rs"]
mod backfill_waits;
#[path = "simulator_rules/hand_overs.rs"]
mod hand_overs;
#[path = "simulator_rules/parity.rs"]
mod parity;
#[path = "simulator_rules/task_waits.rs"]
mod task_waits;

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

#[task]
async fn fetch_three_times(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn posts_a_region(_run: Run) -> TaskResult<u32> {
    Ok(1)
}

#[task]
async fn fetch_a_region(_run: Run, _date: ForDate, dry_run: DryRun, region: u32) -> TaskResult<()> {
    let _ = (region, dry_run);
    Ok(())
}

#[task]
async fn has_unreadable_dates(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn needs_unreadable_dates(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

/// A calendar that cannot be read: a start of a task that needs it on the same date does not call
/// it, so the run starts, and preparing the run is the first thing that calls it.
fn calendar_not_loaded(_date: Date) -> bool {
    panic!("the calendar is not loaded")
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
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("rules", move |p| {
        p.task(waits_for_a_worker).start_within(10.minutes());
        p.task(kept_up).expect_success_every(1.hours());
        p.task(needs_it_done).needs(kept_up.done_within(1.hours()));
        p.task(fetch_published_file)
            .if_not_ready_wait_for_next_scheduled_time()
            .ready_by(half_past_eight)
            .schedule(daily_at(time!("18:35")).label("evening").start_within(1.hours()));
        p.task(fetch_twice_an_evening)
            .if_not_ready_wait_for_next_scheduled_time()
            .schedule(daily_at([time!("18:35"), time!("19:05")]).label("twice_an_evening").start_within(1.hours()));
        p.task(fetch_three_times)
            .if_not_ready_wait_for_next_scheduled_time()
            .ready_by(half_past_eight)
            .schedule(daily_at([time!("18:35"), time!("19:05"), time!("20:35")]).label("evening"));
        p.task(posts_a_region);
        p.task(fetch_a_region)
            .if_not_ready_wait_for_next_scheduled_time()
            .after(posts_a_region)
            .schedule(daily_at(time!("18:35")).label("evening").with_input(1_u32));
        p.task(has_unreadable_dates).dates(calendar_not_loaded);
        p.task(needs_unreadable_dates)
            .needs(has_unreadable_dates.done_on_same_date())
            .retries(1)
            .retry_after(1.minutes());
        let ten_minutes = p.task(every_ten_minutes);
        if schedule {
            ten_minutes.schedule(every(10.minutes()).label("ten_minutes").on(loaded_until_tuesday));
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
    let run = sim.start(waits_for_a_worker, ()).await.unwrap().run_id();

    sim.advance_to(monday_at(time!("09:09"))).await;
    assert_eq!(sim.run(run).unwrap().status, RunStatus::Queued);
    sim.advance_by(1.minutes()).await;
    let expired = sim.run(run).unwrap();
    assert_eq!(expired.status, RunStatus::Expired);
    assert_eq!(expired.reason, "Expired: due at 09:00, not started by 09:10 (no worker started it in time).");
}

#[tokio::test]
async fn a_start_that_waits_until_a_time_has_no_queued_reason() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("09:00"))).unwrap();
    let run = sim.start(waits_for_a_worker, ()).wait_until(monday_at(time!("09:05"))).await.unwrap().run_id();
    let queued = sim.run(run).unwrap();
    assert_eq!(queued.queued_because, Some(QueuedBecause::ScheduledLater));
    assert_eq!(queued.reason, "");
}

#[tokio::test]
async fn a_success_exactly_done_within_ago_does_not_meet_the_need() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("09:00"))).unwrap();
    sim.start(kept_up, ()).await.unwrap();
    sim.advance_to(monday_at(time!("10:00"))).await;
    let run = sim.start(needs_it_done, ()).await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(run).unwrap().status, RunStatus::Skipped, "{:?}", sim.run(run).unwrap().reason);
}

#[tokio::test]
async fn a_backfill_success_does_not_keep_a_task_from_being_overdue() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("09:00"))).unwrap();
    sim.start(kept_up, ()).await.unwrap();
    sim.advance_to(monday_at(time!("10:30"))).await;
    assert!(sim.is_overdue(kept_up));

    sim.backfill(kept_up, date!("2026-11-01")..=date!("2026-11-01")).await.unwrap();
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
    sim.pause(Pause::schedule("every_ten_minutes_ten_minutes")).unwrap();
    sim.advance_to(monday_at(time!("09:12"))).await;
    sim.resume(Pause::schedule("every_ten_minutes_ten_minutes")).unwrap();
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
    let record = sim.record(parked.run_id).unwrap();
    assert_eq!(record.run_at, record.expires_at);
    assert_eq!(
        parked.reason,
        "Not ready, checked again at the next scheduled time; fails from 20:30: file not posted."
    );

    sim.advance_by(1.minutes()).await;
    let expired = &sim.runs_of(fetch_published_file)[0];
    assert_eq!((expired.status, expired.calls), (RunStatus::Expired, 1));
    assert_eq!(expired.finished_at, Some(record.expires_at));
}

#[tokio::test]
async fn a_start_with_even_if_queued_keeps_the_interval() {
    let mut sim = with_the_file_missing(time!("20:26"));
    sim.pause(Pause::schedule("fetch_published_file_evening")).unwrap();
    sim.set_duration(fetch_published_file, 2.minutes());
    let run =
        sim.start(fetch_published_file, ()).for_date(date!("2026-11-23")).even_if_queued().await.unwrap().run_id();

    // A start no scheduled time joins waits the default minute between calls: 20:26, 20:29 (ending
    // at 20:31, after the cut-off, yet begun before it), then 20:32, which fails.
    sim.advance_to(monday_at(time!("20:31"))).await;
    let waiting = sim.run(run).unwrap();
    assert_eq!((waiting.status, waiting.calls), (RunStatus::Queued, 2));
    assert_eq!(waiting.queued_because, Some(QueuedBecause::NotReady));
    let record = sim.record(run).unwrap();
    assert!(record.run_at < record.expires_at, "a start with even_if_queued never parks");

    sim.advance_to(monday_at(time!("20:35"))).await;
    let failed = sim.run(run).unwrap();
    assert_eq!((failed.status, failed.calls), (RunStatus::Failed, 3));
    assert_eq!(failed.failed_because, Some(FailedBecause::NotReady));
    assert_eq!(failed.reason, "Still not ready at 20:30: file not posted.");
}

#[tokio::test]
async fn a_plain_start_no_scheduled_time_can_reach_parks_until_it_expires() {
    let mut sim = with_the_file_missing(time!("20:26"));
    sim.pause(Pause::schedule("fetch_published_file_evening")).unwrap();
    sim.set_duration(fetch_published_file, 2.minutes());
    let run = sim.start(fetch_published_file, ()).for_date(date!("2026-11-23")).await.unwrap().run_id();

    // Begun before the cut-off, so it parks; nothing calls it again before its `start_within`.
    sim.advance_to(monday_at(time!("20:35"))).await;
    let parked = sim.run(run).unwrap();
    assert_eq!((parked.status, parked.calls), (RunStatus::Queued, 1));
    let record = sim.record(parked.run_id).unwrap();
    assert_eq!(record.run_at, record.expires_at);

    sim.advance_to(date!("2026-11-24").to_datetime(time!("20:27"))).await;
    let expired = sim.run(run).unwrap();
    assert_eq!((expired.status, expired.calls), (RunStatus::Expired, 1), "{}", sim.timeline());
}

#[tokio::test]
async fn a_plain_start_waits_for_the_next_scheduled_time() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("17:00"))).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&calls);
    sim.stub(fetch_three_times, move |call| {
        seen.lock().unwrap().push(call.now);
        not_ready("file not posted")
    });
    let run = sim.start(fetch_three_times, ()).for_date(date!("2026-11-23")).await.unwrap().run_id();

    sim.advance_to(monday_at(time!("21:00"))).await;
    let at = |time| TimeZone::UTC.to_timestamp(monday_at(time)).unwrap();
    let called = [at(time!("17:00")), at(time!("18:35")), at(time!("19:05")), at(time!("20:35"))];
    assert_eq!(*calls.lock().unwrap(), called, "at the start and at each scheduled time: {}", sim.timeline());
    assert_eq!(sim.runs_of(fetch_three_times).len(), 1, "one run for the date");
    let failed = sim.run(run).unwrap();
    assert_eq!((failed.status, failed.failed_because), (RunStatus::Failed, Some(FailedBecause::NotReady)));
}

/// What makes a run in a fresh simulator.
type MakesARun = fn(&mut Simulator);

/// Whether the one run of `fetch_a_region` that `make` makes, never ready, waits for the task's next
/// scheduled time after its first call rather than `if_not_ready_wait`. The simulator starts at `at`.
async fn parks(at: civil::Time, make: impl FnOnce(&mut Simulator)) -> bool {
    let mut sim = Simulator::stubbed(definition(), monday_at(at)).unwrap();
    sim.stub(fetch_a_region, |_| not_ready("file not posted"));
    sim.stub_ok(posts_a_region, 1);
    make(&mut sim);
    sim.advance_by(10.minutes()).await;
    let runs = sim.runs_of(fetch_a_region);
    let [run] = runs.as_slice() else { panic!("one run of fetch_a_region: {}", sim.timeline()) };
    assert_eq!((run.status, run.queued_because), (RunStatus::Queued, Some(QueuedBecause::NotReady)));
    let record = sim.record(run.run_id).unwrap();
    record.run_at == record.expires_at
}

#[tokio::test]
async fn only_a_run_a_scheduled_time_can_join_parks() {
    let monday = date!("2026-11-23");
    let afternoon = time!("17:00");
    assert!(parks(time!("18:30"), |_| {}).await, "a schedule's run");
    assert!(
        parks(afternoon, |sim| {
            sim.run_now("fetch_a_region_evening").into_future().into_inner().unwrap();
        })
        .await,
        "a run now"
    );
    assert!(
        parks(afternoon, |sim| {
            sim.start(fetch_a_region, 1).for_date(monday).into_future().into_inner().unwrap();
        })
        .await,
        "a plain start"
    );
    assert!(
        parks(afternoon, |sim| {
            sim.start(fetch_a_region, 1).for_date(monday).priority(5).into_future().into_inner().unwrap();
        })
        .await,
        "a start with only a priority"
    );

    let options: [(&str, MakesARun); 6] = [
        ("even_if_queued", |sim| {
            sim.start(fetch_a_region, 1).even_if_queued().into_future().into_inner().unwrap();
        }),
        ("a dry run", |sim| {
            sim.start(fetch_a_region, 1).dry_run().into_future().into_inner().unwrap();
        }),
        ("without_children", |sim| {
            sim.start(fetch_a_region, 1).without_children().into_future().into_inner().unwrap();
        }),
        ("ignore_conditions", |sim| {
            sim.start(fetch_a_region, 1).ignore_conditions().into_future().into_inner().unwrap();
        }),
        ("wait_until", |sim| {
            sim.start(fetch_a_region, 1).wait_until(monday_at(time!("17:05"))).into_future().into_inner().unwrap();
        }),
        ("a timeout", |sim| {
            sim.start(fetch_a_region, 1).timeout(1.minutes()).into_future().into_inner().unwrap();
        }),
    ];
    for (option, start) in options {
        assert!(!parks(afternoon, start).await, "a start with {option}");
    }
    assert!(
        !parks(afternoon, |sim| {
            sim.run_now("fetch_a_region_evening").ignore_conditions().into_future().into_inner().unwrap();
        })
        .await,
        "a run now that ignores conditions"
    );
    assert!(
        !parks(afternoon, |sim| {
            sim.start(posts_a_region, ()).into_future().into_inner().unwrap();
        })
        .await,
        "a link's run, for the input the schedule makes"
    );
    assert!(
        !parks(afternoon, |sim| {
            sim.backfill(fetch_a_region, monday..=monday).with_input(1).into_future().into_inner().unwrap();
        })
        .await,
        "a backfill's run"
    );
    assert!(
        !parks(afternoon, |sim| {
            sim.start(fetch_a_region, 2).for_date(monday).into_future().into_inner().unwrap();
        })
        .await,
        "an input no schedule makes"
    );
}

#[tokio::test]
async fn a_plain_start_after_ready_by_fails_at_its_first_not_ready_call() {
    let mut sim = with_the_file_missing(time!("20:40"));
    let today = sim.start(fetch_published_file, ()).for_date(date!("2026-11-23")).await.unwrap().run_id();
    let past = sim.start(fetch_published_file, ()).for_date(date!("2026-11-20")).await.unwrap().run_id();
    sim.advance_by(1.minutes()).await;
    for run in [today, past] {
        let failed = sim.run(run).unwrap();
        assert_eq!(
            (failed.status, failed.calls, failed.failed_because),
            (RunStatus::Failed, 1, Some(FailedBecause::NotReady)),
            "{}",
            sim.timeline()
        );
    }
}

#[tokio::test]
async fn an_occurrence_during_a_plain_starts_first_call_joins_it() {
    let mut sim = with_the_file_missing(time!("18:34"));
    sim.set_duration(fetch_published_file, 2.minutes());
    let run = sim.start(fetch_published_file, ()).for_date(date!("2026-11-23")).await.unwrap().run_id();

    sim.advance_to(monday_at(time!("18:40"))).await;
    assert_eq!(sim.runs_of(fetch_published_file).len(), 1, "the 18:35 time made no run: {}", sim.timeline());
    let joined: Vec<_> =
        sim.no_runs().iter().map(|no_run| (no_run.schedule.as_str(), no_run.run_id, no_run.because)).collect();
    assert_eq!(joined, [("fetch_published_file_evening", run, SimNoRunBecause::Joined)]);
    let parked = sim.run(run).unwrap();
    assert_eq!(
        (parked.status, parked.calls, parked.queued_because),
        (RunStatus::Queued, 2, Some(QueuedBecause::NotReady)),
        "the 18:35 occurrence woke the running call so it checked again at 18:36 before parking"
    );
    let record = sim.record(run).unwrap();
    assert_eq!(record.run_at, record.expires_at, "then parked: {}", sim.timeline());
}

#[tokio::test]
async fn a_plain_start_under_a_paused_schedule_parks() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("19:00"))).unwrap();
    sim.stub(fetch_three_times, |_| not_ready("file not posted"));
    sim.pause(Pause::schedule("fetch_three_times_evening")).unwrap();
    let run = sim.start(fetch_three_times, ()).for_date(date!("2026-11-23")).await.unwrap().run_id();

    sim.advance_to(monday_at(time!("20:31"))).await;
    let parked = sim.run(run).unwrap();
    assert_eq!((parked.status, parked.calls), (RunStatus::Queued, 1));
    let record = sim.record(parked.run_id).unwrap();
    assert_eq!(record.run_at, record.expires_at);

    // A second plain start joins it and calls it again, from the cut-off on, which fails it.
    let again = sim.start(fetch_three_times, ()).for_date(date!("2026-11-23")).await.unwrap();
    assert_eq!(again, Started::Joined(run));
    sim.advance_to(monday_at(time!("20:40"))).await;
    let failed = sim.run(run).unwrap();
    assert_eq!(
        (failed.status, failed.calls, failed.failed_because),
        (RunStatus::Failed, 2, Some(FailedBecause::NotReady)),
        "{}",
        sim.timeline()
    );
}

#[tokio::test]
async fn a_run_that_ignores_conditions_never_fails_by_ready_by() {
    let mut sim = with_the_file_missing(time!("20:40"));
    sim.pause(Pause::schedule("fetch_published_file_evening")).unwrap();
    let run =
        sim.start(fetch_published_file, ()).for_date(date!("2026-11-23")).ignore_conditions().await.unwrap().run_id();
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
    assert_eq!((parked.status, parked.calls), (RunStatus::Queued, 1));
    let record = sim.record(parked.run_id).unwrap();
    assert_eq!(record.run_at, record.expires_at);
    let run = parked.run_id;

    sim.advance_to(monday_at(time!("19:10"))).await;
    let runs = sim.runs_of(fetch_twice_an_evening);
    assert_eq!(runs.len(), 1, "the 19:05 time made no run of its own: {}", sim.timeline());
    assert_eq!((runs[0].status, runs[0].calls), (RunStatus::Succeeded, 2));
    let joined: Vec<_> =
        sim.no_runs().iter().map(|no_run| (no_run.schedule.as_str(), no_run.run_id, no_run.because)).collect();
    assert_eq!(joined, [("fetch_twice_an_evening_twice_an_evening", run, SimNoRunBecause::Joined)]);
}

#[tokio::test]
async fn a_needed_task_s_failing_dates_rule_fails_the_call_and_is_retried_as_an_error() {
    let mut sim = Simulator::stubbed(definition(), monday_at(time!("09:00"))).unwrap();
    let run = sim.start(needs_unreadable_dates, ()).for_date(date!("2026-11-23")).await.unwrap().run_id();

    sim.advance_by(1.seconds()).await;
    let retried = sim.run(run).unwrap();
    assert_eq!(
        (retried.status, retried.queued_because, retried.attempt),
        (RunStatus::Queued, Some(QueuedBecause::BackingOff), 2),
        "{}",
        sim.timeline()
    );
    assert_eq!(
        retried.reason,
        "Attempt 1 of 2 failed (a rule about the run's date failed: dates rule calendar_not_loaded panicked: the \
         calendar is not loaded); attempt 2 at 09:01."
    );

    sim.advance_by(2.minutes()).await;
    let failed = sim.run(run).unwrap();
    assert_eq!(
        (failed.status, failed.failed_because, failed.attempt),
        (RunStatus::Failed, Some(FailedBecause::Error), 2),
        "{}",
        sim.timeline()
    );
    assert_eq!(
        failed.reason,
        "Failed: a rule about the run's date failed: dates rule calendar_not_loaded panicked: the calendar is not \
         loaded."
    );
}

// By default the worker waits 15 s for its calls, asks the rest to stop and gives them 10 s.
#[tokio::test]
async fn an_outage_interrupts_a_call_that_goes_on_longer_than_a_stopping_worker_waits() {
    let day = date!("2026-11-23");
    let definition = Definition::new("UTC").pipeline("p", |p: &mut Pipeline| {
        p.task(kept_up).timeout(2.hours());
        p.task(waits_for_a_worker);
        p.task(needs_it_done);
    });
    let mut sim = Simulator::stubbed(definition, day.to_datetime(time!("10:00"))).unwrap();
    sim.set_duration(kept_up, 1.hours());
    sim.set_duration(waits_for_a_worker, 20.seconds());
    sim.set_duration(needs_it_done, 20.seconds());
    sim.stub(needs_it_done, |_| fail("stopped halfway"));
    let long = sim.start(kept_up, ()).await.unwrap().run_id();
    let short = sim.start(waits_for_a_worker, ()).await.unwrap().run_id();
    let failing = sim.start(needs_it_done, ()).await.unwrap().run_id();
    sim.run_until_idle().await;
    sim.outage_until(day.to_datetime(time!("20:00"))).await;

    let short = sim.run(short).unwrap();
    assert_eq!((short.status, short.calls), (RunStatus::Succeeded, 1), "it ended while the worker stopped");
    let failing = sim.run(failing).unwrap();
    assert_eq!((failing.status, failing.calls), (RunStatus::Running, 2), "an error after the stop is the stop's");
    assert!(failing.reason.contains("It stopped with: stopped halfway"), "{}", failing.reason);
    let running = sim.run(long).unwrap();
    assert_eq!((running.status, running.calls), (RunStatus::Running, 2), "called again: {:?}", running.reason);
    sim.advance_by(1.hours()).await;
    let ended = sim.run(long).unwrap();
    assert_eq!(
        (ended.status, ended.attempt, ended.interruptions),
        (RunStatus::Succeeded, 1, 1),
        "an interruption spends no try"
    );
}
