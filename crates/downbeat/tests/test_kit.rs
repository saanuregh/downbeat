//! The test kit's whole-day view and typed answers: every schedule's firings on a date, the
//! schedules each deployment's definition has, a lookup error that names an unknown schedule, and
//! a test run: its settings as a task function reads them, and what the function did,
//! such as the starts it made, decoded through the started task's input.

use chrono::{DateTime, NaiveTime, TimeZone, Utc};
use downbeat::prelude::*;
use downbeat::testing::{Firing, RecordedStart, ScheduleLookup, Schedules, TestRun};
use serde_json::json;

#[task]
async fn statement(_run: Run, date: ForDate, broker_id: u32) -> TaskResult<()> {
    let _ = (date, broker_id);
    Ok(())
}

#[task]
async fn fetch(_run: Run, broker_id: u32) -> TaskResult<()> {
    let _ = broker_id;
    Ok(())
}

#[task]
async fn ping(_run: Run) -> TaskResult<()> {
    Ok(())
}

#[task]
async fn seed(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Scheduled only in production.
#[task]
async fn back_up(_run: Run) -> TaskResult<()> {
    Ok(())
}

/// Starts `fetch` twice: once plainly, once with options. Dated, so its starts carry its date.
#[task]
async fn fan_out(run: Run, _date: ForDate) -> TaskResult<()> {
    run.start(fetch, 1).await?;
    let at = Utc.with_ymd_and_hms(2026, 11, 24, 3, 0, 0).unwrap();
    run.start(fetch, 2).priority(5).wait_until(at).without_children().even_if_queued().timeout(90.seconds()).await?;
    run.start(ping, ()).no_timeout().await?;
    Ok(())
}

/// What a task function reads of its run's time: now, today and when it was due.
#[task]
async fn read_clock(run: Run) -> TaskResult<(DateTime<Utc>, NaiveDate, DateTime<Utc>)> {
    Ok((run.now(), run.today(), run.due_at()))
}

/// The date the run was due and today's date.
#[task]
async fn read_dates(run: Run) -> TaskResult<(NaiveDate, NaiveDate)> {
    Ok((run.due_date(), run.today()))
}

/// Counts up from its last checkpoint, saving each step, until asked to stop.
#[task]
async fn count_up(run: Run, steps: u32) -> TaskResult<u32> {
    let mut count = run.last_checkpoint::<u32>().unwrap_or(0);
    for _ in 0..steps {
        if run.is_cancelled() {
            return not_ready("asked to stop");
        }
        count += 1;
        run.checkpoint(&count).await?;
        run.progress(format!("at {count}"));
    }
    Ok(count)
}

/// Writes nothing on a dry run.
#[task]
async fn write_report(_run: Run, dry_run: DryRun) -> TaskResult<String> {
    Ok(if dry_run.is_on() { "would write".into() } else { "written".into() })
}

/// Whether its run is dry, for an account.
#[task]
async fn preview_payout(_run: Run, dry_run: DryRun, account: u32) -> TaskResult<String> {
    Ok(format!("payout {account} dry={}", dry_run.is_on()))
}

/// The deployments the product's definition is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deployment {
    Production,
    Dev,
}

fn brokers(pipeline: &mut Pipeline, deployment: Deployment) {
    pipeline.task(statement).schedule(daily_at([time!("07:00")]).named("statement_morning").input(7));
    let production = deployment == Deployment::Production;
    let fetches = pipeline.task(fetch);
    if production {
        fetches.schedule(daily_at([time!("07:00")]).named("fetch_morning").input(3));
    }
    let back_ups = pipeline.task(back_up);
    if production {
        back_ups.schedule(daily_at([time!("23:00")]).named("nightly_backup"));
    }
    let seeds = pipeline.task(seed);
    if !production {
        seeds.schedule(daily_at([time!("06:00")]).named("seed_dev"));
    }
    pipeline.task(ping).schedule(every(1.hours()).named("hourly_ping")).schedule(
        daily_at([time!("12:00")])
            .named("weekday_ping")
            .decide(|o| Fire::run_if(!matches!(o.weekday(), Weekday::Sat | Weekday::Sun), "the weekend")),
    );
    pipeline.task(fan_out);
    pipeline.task(read_clock);
    pipeline.task(read_dates);
    pipeline.task(count_up);
    pipeline.task(write_report);
    pipeline.task(preview_payout);
    pipeline.task(stops_as_told);
}

fn definition_for(deployment: Deployment) -> Definition {
    let mut definition = Definition::without_state(chrono_tz::Asia::Kolkata);
    definition.pipeline("brokers", move |pipeline| brokers(pipeline, deployment));
    definition
}

fn monday() -> NaiveDate {
    downbeat::date!("2026-11-23")
}

#[test]
fn names_lists_the_schedules_of_each_deployment_s_definition() {
    let production = Schedules::of(definition_for(Deployment::Production)).unwrap();
    assert_eq!(
        production.names(),
        ["fetch_morning", "hourly_ping", "nightly_backup", "statement_morning", "weekday_ping"]
    );
    let dev = Schedules::of(definition_for(Deployment::Dev)).unwrap();
    assert_eq!(dev.names(), ["hourly_ping", "seed_dev", "statement_morning", "weekday_ping"]);
}

#[test]
fn a_day_lists_every_firing_by_time_then_name() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let day: Vec<Firing> = schedules.day(monday()).unwrap();

    let order: Vec<(NaiveTime, &str)> =
        day.iter().map(|firing| (firing.occurrence.local().time(), firing.schedule.as_str())).collect();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(order, sorted);
    let once: Vec<&Firing> = day.iter().filter(|firing| !firing.repeats).collect();
    let once_order: Vec<(NaiveTime, &str)> =
        once.iter().map(|firing| (firing.occurrence.local().time(), firing.schedule.as_str())).collect();
    assert_eq!(
        &once_order[..2],
        [
            (NaiveTime::from_hms_opt(7, 0, 0).unwrap(), "fetch_morning"),
            (NaiveTime::from_hms_opt(7, 0, 0).unwrap(), "statement_morning"),
        ]
    );
    assert!(day.iter().all(|firing| firing.schedule != "seed_dev"), "seed_dev is for dev only");

    let fetch_firing = once[0];
    assert_eq!(
        (fetch_firing.task.as_str(), &fetch_firing.input, fetch_firing.for_date, fetch_firing.repeats),
        ("fetch", &json!(3), None, false)
    );
    let statement_firing = once[1];
    assert_eq!((statement_firing.task.as_str(), statement_firing.for_date), ("statement", Some(monday())));

    let pings: Vec<_> = day.iter().filter(|firing| firing.repeats).map(|firing| firing.occurrence.clone()).collect();
    assert_eq!(pings, schedules.on("hourly_ping", monday()).unwrap());
    assert!(day.iter().filter(|firing| firing.repeats).all(|firing| firing.schedule == "hourly_ping"));
}

#[test]
fn a_day_says_why_a_rule_skips_an_occurrence_and_on_lists_only_those_that_run() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let saturday = downbeat::date!("2026-11-28");
    let skipped: Vec<_> = schedules
        .day(saturday)
        .unwrap()
        .into_iter()
        .filter(|firing| firing.schedule == "weekday_ping")
        .map(|firing| firing.skipped)
        .collect();
    assert_eq!(skipped, [Some("the weekend (the schedule's rule)".to_owned())]);
    assert!(schedules.on("weekday_ping", saturday).unwrap().is_empty());

    let monday_ping = schedules.day(monday()).unwrap().into_iter().find(|firing| firing.schedule == "weekday_ping");
    assert_eq!(monday_ping.map(|firing| firing.skipped), Some(None));
    assert_eq!(schedules.on("weekday_ping", monday()).unwrap().len(), 1);
}

#[test]
fn a_lookup_names_a_schedule_the_definition_does_not_have() {
    let schedules = Schedules::of(definition_for(Deployment::Production)).unwrap();
    let typo = schedules.on("fetch_mornin", monday()).unwrap_err();
    assert_eq!(typo, ScheduleLookup::Unknown("fetch_mornin".into()));
    assert_eq!(typo.to_string(), "there is no schedule named fetch_mornin");

    let in_dev_only = schedules.on("seed_dev", monday()).unwrap_err();
    assert_eq!(in_dev_only, ScheduleLookup::Unknown("seed_dev".into()));
}

#[tokio::test]
async fn a_test_reads_a_tasks_starts_through_its_input_type() {
    let run = TestRun::dated(fan_out, monday());
    assert_eq!(fan_out.test(&run).await, Outcome::Succeeded(()));

    let started: Vec<RecordedStart<u32>> = run.started(fetch);
    assert_eq!(started.iter().map(|start| start.input).collect::<Vec<_>>(), [1, 2]);
    assert_eq!((started[0].priority, started[0].timeout), (None, None));
    let second = &started[1];
    assert_eq!(second.priority, Some(5));
    assert_eq!(second.wait_until, Some(Utc.with_ymd_and_hms(2026, 11, 24, 3, 0, 0).unwrap()));
    assert!(second.without_children && second.even_if_queued && !second.dry_run && !second.ignore_conditions);
    assert_eq!(second.for_date, Some(monday()));
    assert_eq!(second.timeout, Some(std::time::Duration::from_secs(90)));

    assert_eq!(run.started(ping)[0].timeout, Some(std::time::Duration::ZERO), "zero is no timeout");
    let order: Vec<String> = run.started_all().into_iter().map(|start| start.task).collect();
    assert_eq!(order, ["fetch", "fetch", "ping"], "started_all keeps every start, in order");
}

#[tokio::test]
async fn a_test_run_reads_the_time_and_date_it_is_given() {
    // 20:00 UTC on Monday is 01:30 on Tuesday in Kolkata.
    let instant = Utc.with_ymd_and_hms(2026, 11, 23, 20, 0, 0).unwrap();
    let due = Utc.with_ymd_and_hms(2026, 11, 23, 3, 45, 0).unwrap();
    let run = TestRun::new(read_clock).due(due).clock_at(instant).in_zone(chrono_tz::Asia::Kolkata);
    let Outcome::Succeeded((now, today, due_at)) = read_clock.test(&run).await else { panic!("the clock reads") };
    assert_eq!((now, today), (instant, downbeat::date!("2026-11-24")));
    assert_eq!(due_at, due, "the clock does not move the due time");
    let Outcome::Succeeded((_, today, _)) = read_clock.test(&TestRun::new(read_clock).clock_at(instant)).await else {
        panic!("the clock reads")
    };
    assert_eq!(today, monday(), "a test run's zone is UTC unless given");
}

#[tokio::test]
async fn a_run_due_before_midnight_and_called_after_it_keeps_its_due_date() {
    // 18:20 UTC on Monday is 23:50 in Kolkata; 18:32 UTC is 00:02 on Tuesday there.
    let due = Utc.with_ymd_and_hms(2026, 11, 23, 18, 20, 0).unwrap();
    let late = Utc.with_ymd_and_hms(2026, 11, 23, 18, 32, 0).unwrap();
    let run = TestRun::new(read_dates).due(due).clock_at(late).in_zone(chrono_tz::Asia::Kolkata);
    let Outcome::Succeeded((due_date, today)) = read_dates.test(&run).await else { panic!("the dates read") };
    assert_eq!((due_date, today), (monday(), downbeat::date!("2026-11-24")));
}

#[tokio::test]
async fn a_test_run_without_a_time_reads_the_real_clock() {
    let before = Utc::now();
    let Outcome::Succeeded((now, _, _)) = read_clock.test(&TestRun::new(read_clock)).await else {
        panic!("the clock reads")
    };
    assert!(before <= now && now <= Utc::now());
}

#[tokio::test]
async fn a_test_run_continues_from_a_checkpoint_and_records_the_ones_saved() {
    let run = TestRun::new(count_up).last_checkpoint(&40_u32);
    assert_eq!(count_up.test(&run, 2).await, Outcome::Succeeded(42));
    assert_eq!(run.checkpoints::<u32>(), [41, 42]);
    assert_eq!(run.progress_lines(), ["at 41", "at 42"]);
}

#[tokio::test]
async fn a_cancelled_test_run_is_asked_to_stop() {
    let run = TestRun::new(count_up).already_cancelled();
    assert_eq!(count_up.test(&run, 2).await, Outcome::NotReady("asked to stop".into()));
    assert!(run.checkpoints::<u32>().is_empty());
}

/// Once asked to stop, ends as `how` says: 0 an error, 1 `fail`, 2 `Ok`. Before that, an error.
#[task]
async fn stops_as_told(run: Run, how: u32) -> TaskResult<u32> {
    if !run.is_cancelled() {
        return Err(TaskError::msg("broke"));
    }
    match how {
        0 => Err(TaskError::msg("stopped at row 500")),
        1 => fail("the account closed"),
        _ => Ok(how),
    }
}

// Spec 11.2: a failure once the run was asked to stop is the stop's; a decision or a result stands.
#[tokio::test]
async fn a_test_run_asked_to_stop_reads_an_error_as_stopped() {
    let asked = || TestRun::new(stops_as_told).already_cancelled();
    assert_eq!(stops_as_told.test(&asked(), 0).await, Outcome::Stopped("stopped at row 500".into()));
    assert_eq!(stops_as_told.test(&asked(), 1).await, Outcome::Failed("the account closed".into()));
    assert_eq!(stops_as_told.test(&asked(), 2).await, Outcome::Succeeded(2));
    assert_eq!(
        stops_as_told.test(&TestRun::new(stops_as_told), 0).await,
        Outcome::Failed("broke".into()),
        "never asked to stop, an error is a failure"
    );
}

#[tokio::test]
async fn a_dry_test_run_is_a_dry_run() {
    assert_eq!(
        write_report.test(&TestRun::new(write_report).dry_run()).await,
        Outcome::Succeeded("would write".into())
    );
    assert_eq!(write_report.test(&TestRun::new(write_report)).await, Outcome::Succeeded("written".into()));
}

#[tokio::test]
async fn a_test_run_passes_its_dry_run_flag() {
    let dry = TestRun::new(preview_payout).dry_run();
    assert_eq!(preview_payout.test(&dry, 4).await, Outcome::Succeeded("payout 4 dry=true".into()));
    let real = TestRun::new(preview_payout);
    assert_eq!(preview_payout.test(&real, 4).await, Outcome::Succeeded("payout 4 dry=false".into()));
    assert!(DryRun::from(true).is_on() && !DryRun::from(false).is_on(), "a helper's test makes its own");
}
