//! The test kit's whole-day view and typed answers: every schedule's firings on a date, the
//! schedules an environment has, a lookup error that tells a typo from another environment's
//! schedule, and the starts a job made, decoded through the started job's input.

use chrono::{NaiveTime, TimeZone, Utc};
use downbeat::StartedRun;
use downbeat::prelude::*;
use downbeat::testing::{Firing, ScheduleLookup, Schedules};
use serde_json::json;

#[job]
async fn statement(_run: Run, date: ForDate, broker_id: u32) -> JobResult<()> {
    let _ = (date, broker_id);
    Ok(())
}

#[job]
async fn fetch(_run: Run, broker_id: u32) -> JobResult<()> {
    let _ = broker_id;
    Ok(())
}

#[job]
async fn ping(_run: Run) -> JobResult<()> {
    Ok(())
}

#[job]
async fn seed(_run: Run) -> JobResult<()> {
    Ok(())
}

/// Starts `fetch` twice: once plainly, once with options.
#[job]
async fn fan_out(run: Run) -> JobResult<()> {
    run.start(fetch, 1).await?;
    let at = Utc.with_ymd_and_hms(2026, 11, 24, 3, 0, 0).unwrap();
    run.start(fetch, 2).priority(5).not_before(at).without_children().even_if_queued().await?;
    run.start(ping, ()).await?;
    Ok(())
}

fn brokers(pipeline: &mut Pipeline) {
    pipeline.job(statement).schedule(daily_at(["07:00"]).named("statement_morning").input(|_| 7));
    pipeline
        .job(fetch)
        .schedule(daily_at(["07:00"]).named("fetch_morning").in_environments(["production"]).input(|_| 3));
    pipeline.job(ping).schedule(every(1.hours()).between("09:00", "11:00").named("hourly_ping"));
    pipeline.job(seed).schedule(daily_at(["06:00"]).named("seed_dev").in_environments(["dev"]));
    pipeline.job(fan_out);
}

fn definition() -> Definition {
    let mut definition = Definition::new();
    definition.zone("Asia/Kolkata");
    definition.environments(["production", "dev"]);
    definition.pipeline("brokers", brokers);
    definition
}

fn monday() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, 23).unwrap()
}

#[test]
fn names_lists_the_schedules_of_the_environment() {
    let production = Schedules::of(definition(), Some("production")).unwrap();
    assert_eq!(production.names(), ["fetch_morning", "hourly_ping", "statement_morning"]);
    let every = Schedules::of(definition(), None).unwrap();
    assert_eq!(every.names(), ["fetch_morning", "hourly_ping", "seed_dev", "statement_morning"]);
}

#[tokio::test]
async fn a_day_lists_every_firing_by_time_then_name() {
    let schedules = Schedules::of(definition(), Some("production")).unwrap();
    let day: Vec<Firing> = schedules.day(monday()).await.unwrap();

    let order: Vec<(NaiveTime, &str)> =
        day.iter().map(|firing| (firing.occurrence.local().time(), firing.schedule.as_str())).collect();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(order, sorted);
    assert_eq!(
        &order[..2],
        [
            (NaiveTime::from_hms_opt(7, 0, 0).unwrap(), "fetch_morning"),
            (NaiveTime::from_hms_opt(7, 0, 0).unwrap(), "statement_morning"),
        ]
    );
    assert!(day.iter().all(|firing| firing.schedule != "seed_dev"), "seed_dev is for dev only");

    let fetch_firing = &day[0];
    assert_eq!(
        (fetch_firing.job.as_str(), &fetch_firing.input, fetch_firing.for_date, fetch_firing.interval),
        ("fetch", &json!(3), None, false)
    );
    let statement_firing = &day[1];
    assert_eq!((statement_firing.job.as_str(), statement_firing.for_date), ("statement", Some(monday())));

    let pings: Vec<_> = day.iter().filter(|firing| firing.interval).map(|firing| firing.occurrence.clone()).collect();
    assert_eq!(pings, schedules.on("hourly_ping", monday()).await.unwrap());
    assert!(day.iter().filter(|firing| firing.interval).all(|firing| firing.schedule == "hourly_ping"));
}

#[tokio::test]
async fn a_lookup_tells_a_typo_from_another_environments_schedule() {
    let schedules = Schedules::of(definition(), Some("production")).unwrap();
    let typo = schedules.on("fetch_mornin", monday()).await.unwrap_err();
    assert_eq!(typo, ScheduleLookup::Unknown("fetch_mornin".into()));
    assert_eq!(typo.to_string(), "there is no schedule named fetch_mornin");

    let elsewhere = schedules.on("seed_dev", monday()).await.unwrap_err();
    assert_eq!(
        elsewhere,
        ScheduleLookup::NotInEnvironment { schedule: "seed_dev".into(), environment: "production".into() }
    );
    assert_eq!(elsewhere.to_string(), "the schedule seed_dev is not in the environment production");
}

#[tokio::test]
async fn a_test_reads_a_jobs_starts_through_its_input_type() {
    let run = Run::for_test().on_date(monday());
    assert_eq!(fan_out.test(run.clone()).await, Outcome::Succeeded(()));

    let started: Vec<StartedRun<u32>> = run.started(fetch);
    assert_eq!(started.iter().map(|start| start.input).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(started[0].priority, None);
    let second = &started[1];
    assert_eq!(second.priority, Some(5));
    assert_eq!(second.not_before, Some(Utc.with_ymd_and_hms(2026, 11, 24, 3, 0, 0).unwrap()));
    assert!(second.without_children && second.even_if_queued && !second.dry_run && !second.ignore_conditions);
    assert_eq!(second.for_date, Some(monday()));

    assert_eq!(run.started(ping).len(), 1);
    assert_eq!(run.started_jobs().len(), 3, "started_jobs keeps every start, in order");
}

#[test]
fn a_test_run_reads_the_time_and_date_it_is_given() {
    // 20:00 UTC on Monday is 01:30 on Tuesday in Kolkata.
    let instant = Utc.with_ymd_and_hms(2026, 11, 23, 20, 0, 0).unwrap();
    let due = Utc.with_ymd_and_hms(2026, 11, 23, 3, 45, 0).unwrap();
    let run = Run::for_test().due(due).at(instant).in_zone("Asia/Kolkata");
    assert_eq!((run.now(), run.today()), (instant, NaiveDate::from_ymd_opt(2026, 11, 24).unwrap()));
    assert_eq!(run.due_at(), due, "the clock does not move the due time");
    assert_eq!(Run::for_test().at(instant).today(), monday(), "a test run's zone is UTC unless given");
}

#[test]
fn a_test_run_without_a_time_reads_the_real_clock() {
    let before = Utc::now();
    let now = Run::for_test().now();
    assert!(before <= now && now <= Utc::now());
}
