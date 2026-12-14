//! Comprehensive integration tests for `downbeat::testing::Simulator` (no Postgres required).

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use downbeat::chrono::{Datelike, NaiveDate, NaiveDateTime, Weekday};
use downbeat::prelude::*;
use downbeat::rpc::types::{FailedBecause, QueuedBecause};
use downbeat::testing::{BackfillState, Pause, SimError, SimNoRunBecause, SimRunStatus, Simulator};
use downbeat::{Event, Outcome, Started, date};

const HEAVY: Queue = Queue::named("heavy");

#[derive(Debug)]
struct FakeState {
    calls: AtomicU32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TaskData)]
struct Account {
    name: String,
}

#[task]
async fn fetch_feed(run: Run, date: ForDate, state: &FakeState) -> TaskResult<u32> {
    let n = state.calls.fetch_add(1, Ordering::SeqCst) + 1;
    run.progress(format!("fetch #{n} for {date}"));
    Ok(n)
}

#[task]
async fn process_feed(run: Run, count: u32) -> TaskResult<u32> {
    run.checkpoint(&count).await?;
    run.warn(format!("processed {count}"));
    Ok(count * 10)
}

#[task]
async fn run_cli(run: Run) -> TaskResult<()> {
    run.run_program(Program::new("echo").args(["ok"])).await
}

#[task]
async fn two_programs(run: Run) -> TaskResult<()> {
    let first = run.run_program(Program::new("step1")).await;
    if first.is_err() && run.asked_to_stop() {
        let _ = run.run_program(Program::new("step2")).await;
        run.warn("noticed-stop");
    }
    first
}

#[task]
async fn daily_task(_date: ForDate, dry_run: DryRun) -> TaskResult<String> {
    Ok(if dry_run.is_on() { "dry".into() } else { "real".into() })
}

#[task]
async fn account_task(_run: Run, account: Account) -> TaskResult<String> {
    Ok(account.name)
}

#[task]
async fn durable_and_frequent(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn parked_task(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn off_task(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn flaky_task(_run: Run) -> TaskResult<String> {
    Ok("ok".into())
}

fn weekdays(d: NaiveDate) -> bool {
    !matches!(d.weekday(), Weekday::Sat | Weekday::Sun)
}

fn is_wednesday(d: NaiveDate) -> bool {
    d.weekday() == Weekday::Wed
}

fn four_pm(d: NaiveDate) -> NaiveDateTime {
    d.and_time(time!("16:00"))
}

fn five_pm(d: NaiveDate) -> NaiveDateTime {
    d.and_time(time!("17:00"))
}

fn ten_am(d: NaiveDate) -> NaiveDateTime {
    d.and_time(time!("10:00"))
}

fn sim_definition(zone: downbeat::chrono_tz::Tz) -> Definition<FakeState> {
    let mut def =
        Definition::new(zone, || async { Ok::<_, std::convert::Infallible>(FakeState { calls: AtomicU32::new(0) }) });
    def.pipeline("core", |p| {
        p.task(fetch_feed)
            .dates(weekdays)
            .retries(2)
            .retry_after(5.minutes())
            .if_not_ready_wait(10.minutes())
            .schedule(daily_at([time!("09:00"), time!("10:00")]).named("feed_morning"));
        p.task(process_feed).queue(HEAVY).after(fetch_feed.when_changed());
        p.task(run_cli);
        p.task(two_programs);
        p.task(daily_task)
            .dates(weekdays)
            .expect_success_every(26.hours())
            .schedule(daily_at(time!("16:00")).named("daily_task_usual"))
            .instead_on(is_wednesday, daily_at(time!("12:00")).named("daily_task_wed"));
        p.task(account_task).one_at_a_time_per("name");
        p.task(durable_and_frequent)
            .schedule(daily_at(time!("09:00")).named("durable_sched"))
            .schedule(every(10.minutes()).named("frequent_sched"));
        p.task(parked_task)
            .not_before(four_pm)
            .schedule(every(30.minutes()).named("parked_every").start_within(12.hours()).start_by(five_pm));
        p.task(off_task).off_if(true, "disabled in sim").schedule(every(5.minutes()).named("off_sched"));
        p.task(flaky_task)
            .timeout(1.minutes())
            .start_by(ten_am)
            .retries(2)
            .retry_on([Failure::Error, Failure::Timeout, Failure::Crash])
            .retry_after(5.minutes());
    });
    def
}

#[tokio::test]
async fn with_state_runs_real_tasks_replacements_off_tasks_and_programs() {
    let monday = date!("2026-11-23");
    let state = FakeState { calls: AtomicU32::new(0) };
    let mut sim =
        Simulator::with_state(sim_definition(downbeat::chrono_tz::UTC), state, monday.and_time(time!("08:00")))
            .unwrap();

    // Pause frequent_sched/parked_every so this test focuses on core schedules.
    sim.pause(Pause::schedule("frequent_sched"));
    sim.pause(Pause::schedule("parked_every"));
    sim.pause(Pause::schedule("durable_sched"));

    // Run Mon, Tue, Wed (Wed uses `.instead_on` 12:00 replacement).
    sim.run_days(monday, 3).await;

    assert_eq!(sim.runs_of(off_task).len(), 0, "off task never runs");
    assert_eq!(sim.runs_of(fetch_feed).len(), 6, "2 morning fetches x 3 weekdays");
    assert_eq!(sim.runs_of(process_feed).len(), 6, "output increments each fetch so when_changed always runs");
    assert_eq!(sim.runs_of(process_feed)[0].output_as::<u32>(), Some(10));
    assert_eq!(sim.runs_of(process_feed)[0].warnings, vec!["processed 1"]);
    assert_eq!(sim.runs_of(process_feed)[0].checkpoints, vec![serde_json::json!(1)]);

    let daily_runs = sim.runs_of(daily_task);
    assert_eq!(daily_runs.len(), 3);
    assert_eq!(daily_runs[0].schedule.as_deref(), Some("daily_task_usual"));
    assert_eq!(daily_runs[1].schedule.as_deref(), Some("daily_task_usual"));
    assert_eq!(daily_runs[2].schedule.as_deref(), Some("daily_task_wed"));
    assert_eq!(daily_runs[2].due_at, date!("2026-11-25").and_hms_opt(12, 0, 0).unwrap().and_utc());

    // Real task calling run.run_program via sim.on_program:
    sim.on_program(run_cli, |spec| {
        assert_eq!(spec.program(), "echo");
        Outcome::Succeeded(())
    });
    let started = sim.start(run_cli, ()).send().unwrap();
    sim.run_until_idle().await;
    let run = sim.run(started.run_id()).unwrap();
    assert_eq!(run.status, SimRunStatus::Succeeded);
    assert_eq!(run.programs.len(), 1);
    assert!(!sim.timeline().is_empty());
}

#[tokio::test]
async fn rule_1_quiet_joins_loud_and_not_before_park_does_not_churn() {
    let monday = date!("2026-11-23");
    let mut sim =
        Simulator::stubbed(sim_definition(downbeat::chrono_tz::UTC), monday.and_time(time!("08:55"))).unwrap();
    sim.pause(Pause::schedule("feed_morning"));
    sim.pause(Pause::schedule("daily_task_usual"));

    // Hold workers offline while durable (loud, no expiry) fires at 09:00 and frequent (quiet, 10m expiry) fires at 09:10.
    sim.set_workers_online(false);
    sim.advance_to(monday.and_time(time!("09:15"))).await;

    let runs = sim.runs_of(durable_and_frequent);
    assert_eq!(runs.len(), 1, "one deduplicated run");
    // At 09:00, durable (loud) took over any earlier 08:50/09:00 quiet tick or created the run;
    // at 09:10, quiet frequent_sched joined without taking over or shrinking expires_at!
    assert_eq!(runs[0].schedule.as_deref(), Some("durable_sched"));
    assert_eq!(runs[0].expires_at, None);
    assert!(sim.no_runs().iter().any(|nr| nr.schedule == "frequent_sched" && nr.because == SimNoRunBecause::Joined));

    // Bring workers online and let parked_task park until 16:00 across multiple 30-minute ticks.
    sim.set_workers_online(true);
    sim.advance_to(monday.and_time(time!("11:00"))).await;
    let parked = sim.runs_of(parked_task);
    assert_eq!(parked.len(), 1);
    assert_eq!(parked[0].status, SimRunStatus::Queued);
    assert_eq!(parked[0].queued_because, Some(QueuedBecause::ScheduledLater));
    assert_eq!(parked[0].run_at, monday.and_hms_opt(16, 0, 0).unwrap().and_utc());
    assert_eq!(parked[0].calls, 0, "no churn before 16:00");

    // Advance past 16:00 -> parked_task runs once and succeeds!
    sim.advance_to(monday.and_time(time!("16:05"))).await;
    let parked = sim.runs_of(parked_task);
    assert_eq!(parked[0].status, SimRunStatus::Succeeded);
    assert_eq!(parked[0].calls, 1);
}

#[tokio::test]
async fn rule_2_turns_queue_slots_priority_retries_timeouts_crashes_and_latest_start() {
    let monday = date!("2026-11-23");
    let mut sim =
        Simulator::stubbed(sim_definition(downbeat::chrono_tz::UTC), monday.and_time(time!("09:00"))).unwrap();
    sim.pause(Pause::schedule("feed_morning"));
    sim.pause(Pause::schedule("daily_task_usual"));
    sim.pause(Pause::schedule("durable_sched"));
    sim.pause(Pause::schedule("frequent_sched"));
    sim.pause(Pause::schedule("parked_every"));

    // Rule 2: one_at_a_time_per::<Account> serializes same account while running different accounts in parallel.
    sim.stub(account_task, |ctx| Ok(ctx.input.name.clone()));
    sim.set_duration(account_task, 10.minutes());
    let a1 = sim.start(account_task, Account { name: "alpha".into() }).even_if_queued().send().unwrap().run_id();
    let a2 = sim.start(account_task, Account { name: "alpha".into() }).even_if_queued().send().unwrap().run_id();
    let b1 = sim.start(account_task, Account { name: "beta".into() }).even_if_queued().send().unwrap().run_id();
    sim.advance_by(25.minutes()).await;
    assert_eq!(sim.run(a1).unwrap().started_at, sim.run(b1).unwrap().started_at, "different turns run concurrently");
    assert!(sim.run(a2).unwrap().started_at >= sim.run(a1).unwrap().finished_at, "same account serialized by turn_key");

    // Timeout -> retry -> Crash -> retry -> Succeed (with checkpoint preserved).
    let attempt_seen = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&attempt_seen);
    sim.stub(flaky_task, move |ctx| {
        let attempt = ctx.attempt;
        seen.store(attempt, Ordering::SeqCst);
        ctx.checkpoint(&attempt);
        Ok(format!("attempt-{attempt}"))
    });
    // Attempt 1 takes 2m (> 1m timeout -> Timeout!), attempt 2 crashes, attempt 3 takes 10s -> succeeds!
    sim.set_duration_fn(flaky_task, |ctx| if ctx.attempt == 1 { 2.minutes() } else { 10.seconds() });
    let r = sim.start(flaky_task, ()).for_date(monday).send().unwrap().run_id();
    // Advance past timeout on attempt 1 (09:26) and inject crash for attempt 2 before 09:31 retry.
    sim.advance_by(2.minutes()).await;
    assert_eq!(sim.run(r).unwrap().failures, 1);
    sim.crash_next(flaky_task);
    sim.advance_by(25.minutes()).await;
    let finished = sim.run(r).unwrap();
    assert_eq!(finished.status, SimRunStatus::Succeeded);
    assert_eq!(finished.calls, 3);
    assert_eq!(finished.failures, 2);
    assert_eq!(finished.output_as::<String>().as_deref(), Some("attempt-3"));

    // Retry expiring past `start_by(10:00)` via `conditions::check_latest_start`:
    sim.advance_to(monday.and_time(time!("09:57"))).await;
    sim.stub(flaky_task, |_| Err(TaskError::msg("transient")));
    sim.set_duration(flaky_task, 1.seconds());
    let late = sim.start(flaky_task, ()).for_date(monday).even_if_queued().send().unwrap().run_id();
    sim.advance_to(monday.and_time(time!("10:05"))).await;
    let late_run = sim.run(late).unwrap();
    assert_eq!(late_run.status, SimRunStatus::Expired, "retry at 10:02 expired past 10:00 start_by");
}

#[tokio::test]
async fn outage_catchup_dropped_occurrences_overrides_pauses_backfills_and_overdue() {
    let monday = date!("2026-11-23");
    let mut sim =
        Simulator::stubbed(sim_definition(downbeat::chrono_tz::UTC), monday.and_time(time!("08:00"))).unwrap();
    sim.pause(Pause::schedule("durable_sched"));
    sim.pause(Pause::schedule("parked_every"));
    sim.stub_ok(fetch_feed, 1);
    sim.stub_ok(process_feed, 10);
    sim.stub_ok(daily_task, "ok".into());

    // Outage across 09:00..09:35 on frequent_sched (every 10m): fires 09:30 and drops 09:00, 09:10, 09:20.
    sim.advance_to(monday.and_time(time!("08:55"))).await;
    sim.outage_until(monday.and_time(time!("09:35"))).await;
    assert!(sim.events().iter().any(|e| matches!(
        &e.event,
        Event::OccurrencesDropped { schedule, count: 3, .. } if schedule == "frequent_sched"
    )));

    // Pause frequent_sched now; let Monday finish with daily_task succeeding at 16:00.
    sim.pause(Pause::schedule("frequent_sched"));
    sim.run_day(monday).await;
    assert_eq!(sim.runs_of(daily_task).len(), 1);
    assert!(!sim.is_overdue(daily_task));

    // Add dated override for Tuesday -> daily_task does not fire and is NOT overdue.
    let tuesday = date!("2026-11-24");
    sim.add_override("daily_task_usual", tuesday, "holiday");
    sim.run_day(tuesday).await;
    assert_eq!(sim.runs_of(daily_task).len(), 1);
    assert!(!sim.is_overdue(daily_task));

    // Make Wednesday's daily_task fail -> becomes overdue past Wed 18:00 (26h after Mon 16:00 + Tue 24h off = Wed 18:00).
    let wednesday = date!("2026-11-25");
    sim.stub(daily_task, |_| fail_without_retry("broken"));
    sim.run_day(wednesday).await;
    assert!(sim.is_overdue(daily_task));
    assert!(sim.events().iter().any(|e| matches!(&e.event, Event::TaskOverdue { task, .. } if task == "daily_task")));

    // Marking the failed run succeeded triggers TaskRecovered on the next watch pass!
    let failed_id = sim.runs_of(daily_task).last().unwrap().run_id;
    sim.mark_succeeded(failed_id, "fixed").unwrap();
    sim.advance_by(1.minutes()).await;
    assert!(!sim.is_overdue(daily_task));
    assert!(sim.events().iter().any(|e| matches!(&e.event, Event::TaskRecovered { task, .. } if task == "daily_task")));

    // Ordered backfill: stops on Tuesday failure by default.
    sim.stub(daily_task, move |ctx| {
        if ctx.for_date == tuesday {
            return fail_without_retry("tue broken");
        }
        Ok("bf".into())
    });
    let bf1 = sim.backfill(daily_task, monday..=wednesday).send().unwrap();
    assert!(sim.advance_until(|s| s.backfill_state(bf1) != BackfillState::Running, 1.hours()).await);
    assert_eq!(sim.backfill_state(bf1), BackfillState::Stopped);

    // Ordered backfill with continue_on_failure completes all 3 dates in order.
    let bf2 = sim.backfill(daily_task, monday..=wednesday).continue_on_failure().send().unwrap();
    assert!(sim.advance_until(|s| s.backfill_state(bf2) != BackfillState::Running, 1.hours()).await);
    assert_eq!(sim.backfill_state(bf2), BackfillState::Done);

    // Dry run start works for SupportsDryRun tasks.
    sim.use_real(daily_task);
    let dry = sim.start(daily_task, ()).for_date(monday).dry_run().send().unwrap();
    assert!(matches!(dry, Started::New(_)));
    sim.run_until_idle().await;
    assert_eq!(sim.run(dry.run_id()).unwrap().output_as::<String>().as_deref(), Some("dry"));

    // Verify `run_now` works too.
    let manual = sim.run_now("daily_task_usual").for_date(monday).ignore_conditions().send().unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.run(manual.run_id()).unwrap().status, SimRunStatus::Succeeded);
}

#[tokio::test]
async fn dst_spring_forward_and_queue_slots_with_priority() {
    // America/New_York springs forward on 2026-03-08 (02:00 -> 03:00).
    let zone = downbeat::chrono_tz::America::New_York;
    let mut def =
        Definition::new(zone, || async { Ok::<_, std::convert::Infallible>(FakeState { calls: AtomicU32::new(0) }) });
    def.pipeline("dst", |p| {
        p.task(fetch_feed);
        p.task(process_feed);
        p.task(run_cli);
        p.task(two_programs);
        p.task(daily_task);
        p.task(account_task);
        p.task(durable_and_frequent).queue(HEAVY).schedule(daily_at(time!("02:30")).named("spring_task"));
        p.task(parked_task).queue(HEAVY);
        p.task(off_task);
        p.task(flaky_task);
    });
    let mut sim = Simulator::stubbed(def, date!("2026-03-08").and_time(time!("00:00"))).unwrap();
    sim.run_day(date!("2026-03-08")).await;
    let runs = sim.runs_of(durable_and_frequent);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].due_at.with_timezone(&zone).time(), time!("03:00"), "skipped 02:30 fires at 03:00 EDT");

    // Queue capacity = 1 with priority ordering: higher priority runs before lower priority.
    sim.queue_slots(HEAVY, 1);
    sim.set_duration(durable_and_frequent, 5.minutes());
    sim.set_duration(parked_task, 5.minutes());
    let low = sim.start(durable_and_frequent, ()).priority(1).even_if_queued().send().unwrap().run_id();
    let high = sim.start(parked_task, ()).priority(10).even_if_queued().send().unwrap().run_id();
    sim.advance_by(12.minutes()).await;
    assert!(
        sim.run(high).unwrap().started_at < sim.run(low).unwrap().started_at,
        "priority 10 claims the single HEAVY slot before priority 1"
    );
    assert_eq!(sim.run(low).unwrap().skipped_because, None);
    assert_eq!(sim.run(low).unwrap().failed_because, None);
}

#[tokio::test]
async fn mark_succeeded_run_now_and_backfill_match_production_rules() {
    fn wednesday_only(d: NaiveDate) -> bool {
        d.weekday() == Weekday::Wed
    }

    let mut def = Definition::new(chrono_tz::UTC, || async {
        Ok::<_, std::convert::Infallible>(FakeState { calls: AtomicU32::new(0) })
    });
    def.pipeline("sim_parity", |p| {
        p.task(fetch_feed);
        p.task(process_feed);
        p.task(run_cli);
        p.task(two_programs);
        p.task(daily_task);
        p.task(account_task);
        p.task(flaky_task)
            .dates(weekdays)
            .retries(0)
            .schedule(daily_at(time!("09:00")).named("flaky_wed").on(wednesday_only));
        p.task(durable_and_frequent).after(flaky_task);
        p.task(parked_task).dates(weekdays).schedule(daily_at(time!("10:00")).named("parked_daily"));
        p.task(off_task);
    });

    // Monday 2026-11-23: `flaky_wed` is skipped by `.on(wednesday_only)`, so `run_now` returns Conflict.
    let mut sim = Simulator::stubbed(def, date!("2026-11-23").and_time(time!("08:00"))).unwrap();
    sim.stub_ok(flaky_task, "ok".to_owned());
    assert!(matches!(sim.run_now("flaky_wed").send(), Err(SimError::Conflict(_))));

    // `backfill().for_schedule(...)` rejects another task's schedule and ignores `.on` rules.
    assert!(matches!(
        sim.backfill(flaky_task, date!("2026-11-23")..=date!("2026-11-25")).for_schedule("parked_daily").send(),
        Err(SimError::BadRequest(_))
    ));
    let bf =
        sim.backfill(flaky_task, date!("2026-11-23")..=date!("2026-11-25")).for_schedule("flaky_wed").send().unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.backfill_state(bf), BackfillState::Done);
    let bf_dates: Vec<NaiveDate> = sim.runs_of(flaky_task).into_iter().map(|r| r.for_date).collect();
    assert_eq!(bf_dates, [date!("2026-11-23"), date!("2026-11-24"), date!("2026-11-25")]);

    // `mark_succeeded` on a failed parent spawns its downstream child in the same chain.
    sim.stub(flaky_task, |_| Err(TaskError::msg("boom")));
    let failed_id = sim.start(flaky_task, ()).for_date(date!("2026-11-26")).send().unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(failed_id).unwrap().status, SimRunStatus::Failed);
    let chain_id = sim.run(failed_id).unwrap().chain_id;
    assert!(!sim.runs_of(durable_and_frequent).iter().any(|r| r.chain_id == chain_id));

    sim.mark_succeeded(failed_id, "marked").unwrap();
    sim.run_until_idle().await;
    let child = sim.runs_of(durable_and_frequent).into_iter().find(|r| r.chain_id == chain_id);
    assert_eq!(child.map(|r| r.status), Some(SimRunStatus::Succeeded), "mark_succeeded spawned downstream child");

    // On Saturday 2026-11-28, `run_now("parked_daily")` (no `.on` rule) falls back to Friday's default_date.
    sim.advance_to(date!("2026-11-28").and_time(time!("12:00"))).await;
    let sat_id = sim.run_now("parked_daily").send().unwrap().run_id();
    assert_eq!(sim.run(sat_id).unwrap().for_date, date!("2026-11-27"));
}

#[tokio::test]
async fn high_frequency_ten_day_simulation_runs_every_tick() {
    let mut def = Definition::new(chrono_tz::UTC, || async {
        Ok::<_, std::convert::Infallible>(FakeState { calls: AtomicU32::new(0) })
    });
    def.pipeline("high_freq", |p| {
        p.task(fetch_feed);
        p.task(process_feed);
        p.task(run_cli);
        p.task(two_programs);
        p.task(daily_task).expect_success_every(26.hours()).schedule(daily_at(time!("09:00")).named("daily_watched"));
        p.task(account_task);
        p.task(durable_and_frequent).schedule(every(30.seconds()).named("every_30s"));
        p.task(parked_task);
        p.task(off_task);
        p.task(flaky_task);
    });
    let mut sim = Simulator::stubbed(def, date!("2026-11-01").and_time(time!("00:00"))).unwrap();
    sim.run_days(date!("2026-11-01"), 10).await;
    // Watermark starts at 00:00:00, so ticks run from 00:00:30 through day 10 23:59:30 (28,799).
    assert_eq!(sim.runs_of(durable_and_frequent).len(), 10 * 2_880 - 1);
    assert_eq!(sim.runs_of(daily_task).len(), 10);
    assert!(!sim.is_overdue(daily_task));
}

#[tokio::test]
async fn expired_queued_runs_expire_instead_of_executing() {
    let monday = date!("2026-11-23");
    let mut def = Definition::new(chrono_tz::UTC, || async {
        Ok::<_, std::convert::Infallible>(FakeState { calls: AtomicU32::new(0) })
    });
    def.pipeline("expiry_parity", |p| {
        p.task(fetch_feed);
        p.task(process_feed);
        p.task(run_cli);
        p.task(two_programs);
        p.task(daily_task);
        p.task(account_task);
        p.task(durable_and_frequent)
            .queue(HEAVY)
            .schedule(daily_at(time!("09:00")).named("short_window").start_within(10.minutes()));
        p.task(parked_task).queue(HEAVY).timeout(20.minutes());
        p.task(off_task);
        p.task(flaky_task);
    });

    // Caught-up occurrence whose `expires_at == now` (09:10) must expire, never execute.
    let mut sim = Simulator::stubbed(def, monday.and_time(time!("08:55"))).unwrap();
    sim.outage_until(monday.and_time(time!("09:10"))).await;
    let runs = sim.runs_of(durable_and_frequent);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].status, SimRunStatus::Expired, "caught-up run at exact expires_at must expire");
    assert_eq!(runs[0].calls, 0, "expired caught-up run must not execute");

    // Queued run waiting behind a busy slot that frees at exact `expires_at` (09:10) must expire,
    // not execute.
    let tuesday = date!("2026-11-24");
    sim.queue_slots(HEAVY, 1);
    sim.advance_to(tuesday.and_time(time!("08:59"))).await;
    sim.set_duration(parked_task, 11.minutes());
    sim.start(parked_task, ()).for_date(tuesday).send().unwrap();
    sim.advance_to(tuesday.and_time(time!("09:15"))).await;
    let tue_run = sim.runs_of(durable_and_frequent).into_iter().find(|r| r.for_date == tuesday).unwrap();
    assert_eq!(tue_run.status, SimRunStatus::Expired, "run blocked until exact expires_at must expire");
    assert_eq!(tue_run.calls, 0, "expired run must not execute");
}

#[tokio::test]
async fn run_program_failed_retries_and_stopped_cancels_token() {
    let monday = date!("2026-11-23");
    let mut def = Definition::new(chrono_tz::UTC, || async {
        Ok::<_, std::convert::Infallible>(FakeState { calls: AtomicU32::new(0) })
    });
    def.pipeline("program_parity", |p| {
        p.task(fetch_feed);
        p.task(process_feed);
        p.task(run_cli).retries(2).retry_on([Failure::Error]).retry_after(1.minutes());
        p.task(two_programs).retries(0);
        p.task(daily_task);
        p.task(account_task);
        p.task(durable_and_frequent);
        p.task(parked_task);
        p.task(off_task);
        p.task(flaky_task);
    });

    let mut sim = Simulator::of(def, monday.and_time(time!("09:00"))).unwrap();

    // Outcome::Failed maps to TaskEnding::ProgramFailed -> retries under Failure::Error.
    let attempts = Arc::new(AtomicU32::new(0));
    let attempts_clone = Arc::clone(&attempts);
    sim.on_program(run_cli, move |_| {
        let n = attempts_clone.fetch_add(1, Ordering::SeqCst) + 1;
        if n == 1 { Outcome::Failed("transient exit".into()) } else { Outcome::Succeeded(()) }
    });
    let r1 = sim.start(run_cli, ()).even_if_queued().send().unwrap().run_id();
    sim.advance_by(5.minutes()).await;
    let run1 = sim.run(r1).unwrap();
    assert_eq!(run1.status, SimRunStatus::Succeeded, "program failure must retry under Failure::Error");
    assert_eq!(run1.calls, 2);
    assert_eq!(run1.failures, 1);

    // Exhausting retries on Outcome::Failed classifies as FailedBecause::ExitCode.
    sim.on_program(run_cli, |_| Outcome::Failed("permanent exit".into()));
    let r2 = sim.start(run_cli, ()).even_if_queued().send().unwrap().run_id();
    sim.advance_by(10.minutes()).await;
    let run2 = sim.run(r2).unwrap();
    assert_eq!(run2.status, SimRunStatus::Failed);
    assert_eq!(run2.calls, 3);
    assert_eq!(run2.failures, 3);
    assert_eq!(run2.failed_because, Some(FailedBecause::ExitCode));

    // Outcome::Stopped cancels `run.asked_to_stop()` so the task observes it and cannot start step2.
    sim.on_program(two_programs, |_| Outcome::Stopped("shutdown".into()));
    let r3 = sim.start(two_programs, ()).send().unwrap().run_id();
    sim.run_until_idle().await;
    let run3 = sim.run(r3).unwrap();
    assert_eq!(run3.status, SimRunStatus::Failed);
    assert_eq!(run3.warnings, vec!["noticed-stop"], "Outcome::Stopped must cancel run.asked_to_stop()");
    assert_eq!(run3.programs.len(), 1, "second program must not start after Outcome::Stopped");
    assert_eq!(run3.programs[0].program(), "step1");
}

#[tokio::test]
async fn mark_succeeded_enforces_failed_status_output_validation_and_reason() {
    let monday = date!("2026-11-23");
    let mut def = Definition::new(chrono_tz::UTC, || async {
        Ok::<_, std::convert::Infallible>(FakeState { calls: AtomicU32::new(0) })
    });
    def.pipeline("mark_guards", |p| {
        p.task(fetch_feed);
        p.task(process_feed);
        p.task(run_cli);
        p.task(two_programs);
        p.task(daily_task);
        p.task(account_task);
        p.task(durable_and_frequent).after(flaky_task);
        p.task(parked_task);
        p.task(off_task);
        p.task(flaky_task).retries(0).start_within(5.minutes());
    });

    let mut sim = Simulator::stubbed(def, monday.and_time(time!("09:00"))).unwrap();

    // Queued run cannot be marked succeeded.
    sim.set_workers_online(false);
    let queued_id = sim.start(flaky_task, ()).even_if_queued().send().unwrap().run_id();
    assert!(matches!(sim.mark_succeeded(queued_id, "ok"), Err(SimError::Conflict(_))));

    // Running run cannot be marked succeeded.
    sim.set_workers_online(true);
    sim.set_duration(flaky_task, 1.minutes());
    sim.stub_ok(flaky_task, "ok".into());
    sim.run_until_idle().await;
    assert_eq!(sim.run(queued_id).unwrap().status, SimRunStatus::Running);
    assert!(matches!(sim.mark_succeeded(queued_id, "ok"), Err(SimError::Conflict(_))));

    // Succeeded run cannot be marked succeeded.
    sim.advance_by(1.minutes()).await;
    assert_eq!(sim.run(queued_id).unwrap().status, SimRunStatus::Succeeded);
    assert!(matches!(sim.mark_succeeded(queued_id, "ok"), Err(SimError::Conflict(_))));

    // Skipped run cannot be marked succeeded.
    sim.set_duration(flaky_task, 0.seconds());
    sim.stub(flaky_task, |_| skip("nothing to do"));
    let skipped_id = sim.start(flaky_task, ()).even_if_queued().send().unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(skipped_id).unwrap().status, SimRunStatus::Skipped);
    assert!(matches!(sim.mark_succeeded(skipped_id, "ok"), Err(SimError::Conflict(_))));

    // Cancelled run cannot be marked succeeded.
    sim.set_workers_online(false);
    let cancelled_id = sim.start(flaky_task, ()).even_if_queued().send().unwrap().run_id();
    sim.cancel(cancelled_id).unwrap();
    assert_eq!(sim.run(cancelled_id).unwrap().status, SimRunStatus::Cancelled);
    assert!(matches!(sim.mark_succeeded(cancelled_id, "ok"), Err(SimError::Conflict(_))));

    // Expired run cannot be marked succeeded.
    let expired_id = sim.start(flaky_task, ()).even_if_queued().send().unwrap().run_id();
    sim.advance_by(6.minutes()).await;
    assert_eq!(sim.run(expired_id).unwrap().status, SimRunStatus::Expired);
    assert!(matches!(sim.mark_succeeded(expired_id, "ok"), Err(SimError::Conflict(_))));

    // Failed run rejects wrong output type and oversized output.
    sim.set_workers_online(true);
    sim.stub(flaky_task, |_| Err(TaskError::msg("boom")));
    let failed_id = sim.start(flaky_task, ()).even_if_queued().send().unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(failed_id).unwrap().status, SimRunStatus::Failed);
    assert!(
        matches!(sim.mark_succeeded(failed_id, 42_u32), Err(SimError::BadInput(_))),
        "wrong output type must fail validation"
    );
    let oversized = "x".repeat(70 * 1024);
    assert!(
        matches!(sim.mark_succeeded(failed_id, oversized), Err(SimError::BadInput(_))),
        "oversized output must fail MAX_VALUE_BYTES check"
    );
    assert_eq!(sim.run(failed_id).unwrap().status, SimRunStatus::Failed, "rejected mark leaves run Failed");

    // Valid mark formats reason via reasons::marked_succeeded.
    sim.mark_succeeded(failed_id, "repaired").unwrap();
    let marked = sim.run(failed_id).unwrap();
    assert_eq!(marked.status, SimRunStatus::Succeeded);
    assert!(
        marked.reason.as_deref().is_some_and(|r| r.starts_with("Marked as succeeded by simulator:")),
        "reason should come from reasons::marked_succeeded, got {:?}",
        marked.reason
    );

    // Cancelled chain: mark_succeeded marks the failed parent succeeded without spawning children.
    let failed_in_cancelled = sim.start(flaky_task, ()).even_if_queued().send().unwrap().run_id();
    sim.run_until_idle().await;
    assert_eq!(sim.run(failed_in_cancelled).unwrap().status, SimRunStatus::Failed);
    let cancelled_chain = sim.run(failed_in_cancelled).unwrap().chain_id;
    sim.cancel_chain(cancelled_chain).unwrap();
    assert!(matches!(sim.cancel_chain(cancelled_chain), Err(SimError::Conflict(_))));
    assert!(matches!(sim.cancel_chain(uuid::Uuid::nil()), Err(SimError::UnknownChain(_))));

    sim.mark_succeeded(failed_in_cancelled, "repaired-after-cancel").unwrap();
    sim.run_until_idle().await;
    assert_eq!(sim.run(failed_in_cancelled).unwrap().status, SimRunStatus::Succeeded);
    assert!(
        !sim.runs_of(durable_and_frequent).iter().any(|r| r.chain_id == cancelled_chain),
        "mark_succeeded must not spawn children in a cancelled chain"
    );
}

#[tokio::test]
async fn manual_join_preserves_scheduled_due_at() {
    let monday = date!("2026-11-23");
    let mut def = Definition::new(chrono_tz::UTC, || async {
        Ok::<_, std::convert::Infallible>(FakeState { calls: AtomicU32::new(0) })
    });
    def.pipeline("join_due_at", |p| {
        p.task(fetch_feed);
        p.task(process_feed);
        p.task(run_cli);
        p.task(two_programs);
        p.task(daily_task).schedule(daily_at(time!("09:00")).named("daily_nine"));
        p.task(account_task);
        p.task(durable_and_frequent);
        p.task(parked_task);
        p.task(off_task);
        p.task(flaky_task);
    });

    let mut sim = Simulator::stubbed(def, monday.and_time(time!("08:55"))).unwrap();
    sim.set_workers_online(false);
    sim.advance_to(monday.and_time(time!("09:05"))).await;

    let sched_due = monday.and_hms_opt(9, 0, 0).unwrap().and_utc();
    let sched_runs = sim.runs_of(daily_task);
    assert_eq!(sched_runs.len(), 1);
    let sched_id = sched_runs[0].run_id;
    assert_eq!(sched_runs[0].due_at, sched_due);

    // Manual start at 09:05 joins the scheduled queued run without clobbering its 09:00 due_at.
    let joined = sim.start(daily_task, ()).for_date(monday).send().unwrap();
    assert_eq!(joined, Started::Joined(sched_id));
    assert_eq!(sim.run(sched_id).unwrap().due_at, sched_due, "manual join must preserve scheduled due_at");

    // Non-scheduled queued run still widens due_at when joined by a later manual start.
    let manual1 = sim.start(parked_task, ()).for_date(monday).send().unwrap().run_id();
    sim.advance_to(monday.and_time(time!("09:10"))).await;
    let manual2 = sim.start(parked_task, ()).for_date(monday).send().unwrap();
    assert_eq!(manual2, Started::Joined(manual1));
    assert_eq!(
        sim.run(manual1).unwrap().due_at,
        monday.and_hms_opt(9, 10, 0).unwrap().and_utc(),
        "non-scheduled queued run widens due_at on join"
    );
}
