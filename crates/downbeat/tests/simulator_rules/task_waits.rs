//! A task wait (`.waits_for`): a run whose awaited task has not succeeded for its date stays
//! queued, names every unmet wait, is looked at again every five minutes, and expires at its
//! latest start. A success wakes it at once. The wait sits after the needs and before
//! `.when_changed()`.

use downbeat::date;
use downbeat::prelude::*;
use downbeat::rpc::types::{QueuedBecause, RunStatus, SkippedBecause};
use downbeat::testing::{Pause, Simulator, TaskRef};
use uuid::Uuid;

#[task]
async fn insert_north(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn insert_south(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn clear_quotes(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn insert_west(_run: Run, _date: ForDate, _dry_run: DryRun) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn publishes_quotes(_run: Run, _date: ForDate) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn reads_prices(_run: Run, _date: ForDate, source: u32) -> TaskResult<u32> {
    Ok(source)
}

#[task]
async fn upserts_prices(_run: Run, prices: u32) -> TaskResult<()> {
    let _ = prices;
    Ok(())
}

fn end_of_day(date: Date) -> civil::DateTime {
    date.to_datetime(time!("23:30"))
}

fn weekdays(date: Date) -> bool {
    !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday)
}

/// A Thursday.
const DAY: Date = date!("2026-12-17");

fn at(time: civil::Time) -> civil::DateTime {
    DAY.to_datetime(time)
}

/// `clear_quotes` waits for both inserts, and starts by 23:30.
fn both_inserts() -> Definition {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("quotes", |p| {
        p.task(insert_north);
        p.task(insert_south);
        p.task(clear_quotes)
            .waits_for(insert_north.done_on_same_date())
            .waits_for(insert_south.done_on_same_date())
            .start_by(end_of_day);
    });
    definition
}

async fn start_clear_quotes(sim: &mut Simulator, on: Date) -> Uuid {
    let run = sim.start(clear_quotes, ()).for_date(on).await.unwrap().run_id();
    sim.run_until_idle().await;
    run
}

async fn succeed(sim: &mut Simulator, task: impl TaskRef<Input = ()>) {
    sim.start(task, ()).for_date(DAY).await.unwrap();
    sim.run_until_idle().await;
}

fn utc(time: civil::Time) -> Timestamp {
    downbeat::jiff::tz::TimeZone::UTC.to_timestamp(at(time)).unwrap()
}

#[tokio::test]
async fn a_run_waits_for_two_tasks_and_names_the_unmet_one() {
    let mut sim = Simulator::stubbed(both_inserts(), at(time!("19:00"))).unwrap();
    let run = start_clear_quotes(&mut sim, DAY).await;
    let waiting = sim.run(run).unwrap();
    assert_eq!((waiting.status, waiting.calls), (RunStatus::Queued, 0));
    assert_eq!(waiting.queued_because, Some(QueuedBecause::WaitingForTask));
    assert_eq!(
        waiting.reason,
        "Waiting for insert_north and insert_south to succeed for 2026-12-17; it starts when they have, and expires \
         at 23:30 (end_of_day)."
    );
    assert_eq!(sim.record(run).unwrap().run_at, utc(time!("19:05")), "looked at again in five minutes");

    succeed(&mut sim, insert_north).await;
    sim.advance_to(at(time!("19:05"))).await;
    let waiting = sim.run(run).unwrap();
    assert_eq!((waiting.status, waiting.calls), (RunStatus::Queued, 0));
    assert_eq!(
        waiting.reason,
        "Waiting for insert_south to succeed for 2026-12-17; it starts when it has, and expires at 23:30 (end_of_day)."
    );

    succeed(&mut sim, insert_south).await;
    sim.advance_to(at(time!("19:10"))).await;
    let done = sim.run(run).unwrap();
    assert_eq!((done.status, done.calls), (RunStatus::Succeeded, 1), "{}", done.reason);
}

#[tokio::test]
async fn a_waiting_run_says_when_it_expires_whatever_ends_it_first() {
    let definition = || {
        Definition::new("UTC").pipeline("quotes", |p| {
            p.task(insert_north);
            p.task(clear_quotes)
                .waits_for(insert_north.done_on_same_date())
                .start_by(end_of_day)
                .start_within(2.hours())
                .schedule(daily_at(time!("19:00")).start_within(30.minutes()));
        })
    };
    let waits = "Waiting for insert_north to succeed for 2026-12-17; it starts when it has";
    let mut sim = Simulator::stubbed(definition(), at(time!("19:10"))).unwrap();
    let run = start_clear_quotes(&mut sim, DAY).await;
    let within = "expires at 21:10 (start_within: 2h)";
    assert_eq!(sim.run(run).unwrap().reason, format!("{waits}, and {within}."));
    sim.advance_to(at(time!("21:11"))).await;
    let expired = sim.run(run).unwrap();
    assert_eq!(expired.status, RunStatus::Expired);
    assert_eq!(expired.reason, format!("Expired: due at 19:10, not started by 21:10 ({waits})."), "the time only once");

    // The schedule's own window ends its run sooner than the task's `start_within`.
    let mut sim = Simulator::stubbed(definition(), at(time!("18:59"))).unwrap();
    sim.advance_to(at(time!("19:01"))).await;
    assert_eq!(sim.runs_of(clear_quotes)[0].reason, format!("{waits}, and expires at 19:30."));
}

#[tokio::test]
async fn a_wait_never_met_expires_at_its_latest_start() {
    let mut sim = Simulator::stubbed(both_inserts(), at(time!("23:00"))).unwrap();
    let run = start_clear_quotes(&mut sim, DAY).await;
    sim.advance_to(at(time!("23:30"))).await;
    assert_eq!(sim.run(run).unwrap().status, RunStatus::Queued, "23:30 is not past the latest start");
    assert_eq!(
        sim.record(run).unwrap().run_at,
        utc(time!("23:30:01")),
        "the look after 23:30 comes just past the latest start, not five minutes later"
    );

    sim.advance_to(at(time!("23:31"))).await;
    let expired = sim.run(run).unwrap();
    assert_eq!((expired.status, expired.calls), (RunStatus::Expired, 0));
    assert_eq!(expired.finished_at, Some(utc(time!("23:30:01"))));
    assert_eq!(expired.reason, "Expired: its latest start for 2026-12-17 was 2026-12-17 23:30 (end_of_day).");
    let finished =
        sim.events().iter().find(|event| matches!(&event.event, Event::Finished(view) if view.run_id == run));
    assert!(finished.is_some_and(|event| event.event.needs_attention()), "an expired wait alerts");
}

#[tokio::test]
async fn an_awaited_task_that_is_off_or_has_no_such_date_is_met() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("quotes", |p| {
        p.task(insert_north).off_if(true, "no northern market here");
        p.task(insert_south).dates(weekdays);
        p.task(clear_quotes)
            .waits_for(insert_north.done_on_same_date())
            .waits_for(insert_south.done_on_same_date())
            .start_by(end_of_day);
    });
    let mut sim = Simulator::stubbed(definition, at(time!("19:00"))).unwrap();

    let saturday = start_clear_quotes(&mut sim, date!("2026-12-19")).await;
    assert_eq!(sim.run(saturday).unwrap().status, RunStatus::Succeeded, "neither insert has 2026-12-19");

    let thursday = start_clear_quotes(&mut sim, DAY).await;
    let waiting = sim.run(thursday).unwrap();
    assert_eq!(waiting.queued_because, Some(QueuedBecause::WaitingForTask));
    assert!(waiting.reason.starts_with("Waiting for insert_south to succeed"), "{}", waiting.reason);
}

#[tokio::test]
async fn the_wait_sits_after_the_needs_and_before_when_changed() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("quotes", |p| {
        p.task(insert_north);
        p.task(insert_south);
        p.task(clear_quotes)
            .needs(insert_north.done_on_same_date())
            .waits_for(insert_south.done_on_same_date())
            .schedule(daily_at(time!("19:00")).unless_already_done());
        p.task(reads_prices);
        p.task(upserts_prices).after(reads_prices.when_changed()).waits_for(insert_south.done_on_same_date());
    });
    let mut sim = Simulator::stubbed(definition, at(time!("18:59"))).unwrap();
    sim.stub_ok(reads_prices, 7);

    // An unmet need skips the run at once: it does not wait.
    let unneeded = start_clear_quotes(&mut sim, DAY).await;
    let skipped = sim.run(unneeded).unwrap();
    assert_eq!(skipped.skipped_because, Some(SkippedBecause::NeedNotMet), "{}", skipped.reason);

    // A scheduled run waits; the same work succeeding meanwhile skips it at its next look.
    succeed(&mut sim, insert_north).await;
    sim.advance_to(at(time!("19:00"))).await;
    let scheduled = sim.runs_of(clear_quotes).last().unwrap().run_id;
    assert_eq!(sim.run(scheduled).unwrap().queued_because, Some(QueuedBecause::WaitingForTask));
    sim.start(clear_quotes, ()).for_date(DAY).ignore_conditions().await.unwrap();
    sim.run_until_idle().await;
    sim.advance_to(at(time!("19:05"))).await;
    let done_already = sim.run(scheduled).unwrap();
    assert_eq!(done_already.skipped_because, Some(SkippedBecause::AlreadyDone), "{}", done_already.reason);

    // Two hand-overs of the same prices, from two sources, wait; the first to go is compared with
    // nothing and runs, the second is compared once its wait is over, with the first's success.
    sim.start(reads_prices, 1).for_date(DAY).await.unwrap();
    sim.run_until_idle().await;
    sim.advance_to(at(time!("19:06"))).await;
    sim.start(reads_prices, 2).for_date(DAY).await.unwrap();
    sim.run_until_idle().await;
    let children: Vec<_> = sim.runs_of(upserts_prices).iter().map(|run| run.run_id).collect();
    assert!(
        children.iter().all(|child| sim.run(*child).unwrap().queued_because == Some(QueuedBecause::WaitingForTask)),
        "{:?}",
        sim.runs_of(upserts_prices)
    );
    succeed(&mut sim, insert_south).await;
    sim.advance_to(at(time!("19:15"))).await;
    let ended: Vec<_> = children.iter().map(|child| sim.run(*child).unwrap()).collect();
    assert_eq!(ended[0].status, RunStatus::Succeeded, "{}", ended[0].reason);
    assert_eq!(ended[1].skipped_because, Some(SkippedBecause::ParentOutputUnchanged), "{}", ended[1].reason);
}

#[tokio::test]
async fn a_waiting_run_is_called_the_instant_its_last_awaited_task_succeeds() {
    let mut sim = Simulator::stubbed(both_inserts(), at(time!("19:00"))).unwrap();
    let run = start_clear_quotes(&mut sim, DAY).await;
    sim.advance_to(at(time!("19:01"))).await;
    succeed(&mut sim, insert_north).await;
    let waiting = sim.run(run).unwrap();
    assert_eq!((waiting.status, waiting.calls), (RunStatus::Queued, 0));
    assert!(
        waiting.reason.starts_with("Waiting for insert_south to succeed"),
        "looked at again at once: {}",
        waiting.reason
    );
    assert_eq!(sim.record(run).unwrap().run_at, utc(time!("19:06")));

    sim.advance_to(at(time!("19:02"))).await;
    succeed(&mut sim, insert_south).await;
    let done = sim.run(run).unwrap();
    assert_eq!((done.status, done.calls), (RunStatus::Succeeded, 1), "{}", done.reason);
    assert_eq!(done.started_at, Some(utc(time!("19:02"))), "called in the instant insert_south succeeded");
}

#[tokio::test]
async fn a_plain_start_joins_a_waiting_run_and_keeps_its_sentence() {
    let mut sim = Simulator::stubbed(both_inserts(), at(time!("19:00"))).unwrap();
    let run = start_clear_quotes(&mut sim, DAY).await;
    let sentence = sim.run(run).unwrap().reason;
    // Paused, so nothing looks at it again and the join's own writes show.
    sim.pause(Pause::task(clear_quotes)).unwrap();
    sim.advance_to(at(time!("19:01"))).await;

    let joined = sim.start(clear_quotes, ()).for_date(DAY).await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(joined, run, "the start joined the waiting run");
    let waiting = sim.run(run).unwrap();
    assert_eq!(waiting.queued_because, Some(QueuedBecause::WaitingForTask));
    assert_eq!(waiting.reason, sentence);
    assert_eq!(sim.record(run).unwrap().run_at, utc(time!("19:01")), "the join still brings the look forward");

    sim.resume(Pause::task(clear_quotes)).unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.record(run).unwrap().run_at, utc(time!("19:06")), "looked at at once, and waits on");
}

#[tokio::test]
async fn ignore_conditions_goes_now_and_its_later_looks_do_not_loop() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("quotes", |p| {
        p.task(insert_north);
        p.task(insert_south);
        p.task(clear_quotes)
            .waits_for(insert_north.done_on_same_date())
            .waits_for(insert_south.done_on_same_date())
            .start_by(end_of_day);
        p.task(publishes_quotes).after(clear_quotes).waits_for(insert_south.done_on_same_date()).start_by(end_of_day);
    });
    let mut sim = Simulator::stubbed(definition, at(time!("23:45"))).unwrap();

    let run = sim.start(clear_quotes, ()).for_date(DAY).ignore_conditions().await.unwrap().run_id();
    sim.run_until_idle().await;
    let done = sim.run(run).unwrap();
    assert_eq!((done.status, done.calls), (RunStatus::Succeeded, 1), "it goes now: {}", done.reason);

    // Its chain ignores conditions, so the child skips the window, past 23:30, and still waits; its
    // next look is five minutes on, not the past latest start, at which it would be claimed at every poll.
    let child = sim.runs_of(publishes_quotes)[0].run_id;
    assert_eq!(sim.run(child).unwrap().queued_because, Some(QueuedBecause::WaitingForTask));
    assert_eq!(sim.record(child).unwrap().run_at, utc(time!("23:50")));
    sim.advance_to(at(time!("23:52"))).await;
    assert_eq!(sim.record(child).unwrap().run_at, utc(time!("23:55")));

    succeed(&mut sim, insert_south).await;
    let child = sim.run(child).unwrap();
    assert_eq!((child.status, child.started_at), (RunStatus::Succeeded, Some(utc(time!("23:52")))), "{}", child.reason);
}

#[tokio::test]
async fn mark_as_succeeded_wakes_and_a_dry_run_does_not() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("quotes", |p| {
        p.task(insert_west);
        p.task(clear_quotes).waits_for(insert_west.done_on_same_date());
    });
    let mut sim = Simulator::stubbed(definition, at(time!("19:00"))).unwrap();
    let run = start_clear_quotes(&mut sim, DAY).await;

    sim.advance_to(at(time!("19:01"))).await;
    let dry = sim.start(insert_west, ()).for_date(DAY).dry_run().await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(dry).unwrap().status, RunStatus::Succeeded);
    assert_eq!(sim.record(run).unwrap().run_at, utc(time!("19:05")), "a dry run's success wakes nothing");

    sim.advance_to(at(time!("19:02"))).await;
    sim.stub(insert_west, |_| fail("the feed was cut off"));
    let failed = sim.start(insert_west, ()).for_date(DAY).await.unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(failed).unwrap().status, RunStatus::Failed);
    sim.mark_succeeded(failed, ()).unwrap();
    sim.run_until_idle().await;
    let done = sim.run(run).unwrap();
    assert_eq!((done.status, done.started_at), (RunStatus::Succeeded, Some(utc(time!("19:02")))), "{}", done.reason);
}

/// A run waiting for a task is pushed five minutes ahead at each look, so the overdue watch counts
/// its task's wait from when the run was made, not from that moving time.
#[tokio::test]
async fn a_task_whose_only_run_waits_becomes_overdue() {
    let mut definition = Definition::new("UTC");
    definition = definition.pipeline("quotes", |p| {
        p.task(insert_north);
        p.task(clear_quotes).waits_for(insert_north.done_on_same_date()).expect_success_every(1.hours());
    });
    let mut sim = Simulator::stubbed(definition, at(time!("09:00"))).unwrap();
    start_clear_quotes(&mut sim, DAY).await;
    sim.advance_to(at(time!("11:00"))).await;
    let overdue = sim
        .events()
        .iter()
        .any(|event| matches!(&event.event, Event::TaskOverdue { task, .. } if task == "clear_quotes"));
    assert!(overdue, "{}", sim.timeline());
}
