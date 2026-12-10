//! A scheduled occurrence that asks for work another scheduled occurrence queued takes that run
//! over while it is still queued (spec section 5, rules 5.2 and 5.5); any other join merges.

use crate::support;

use std::time::Duration;

use chrono::{DateTime, NaiveTime, Utc};
use downbeat::rpc::Request;
use downbeat::rpc::types::{CalendarDay, RunStatus};
use downbeat::{InAppClient, measure};
use downbeat_e2e::*;
use sqlx::PgPool;
use support::rpc::local_rpc_with;
use support::{Database, SOON};
use uuid::Uuid;

/// A run's id, priority, due time and expiry.
type TickerRun = (Uuid, i16, DateTime<Utc>, Option<DateTime<Utc>>);

/// The one queued run of `ticker`.
async fn the_ticker_run(pool: &PgPool) -> TickerRun {
    let runs: Vec<TickerRun> =
        sqlx::query_as("SELECT run_id, priority, due_at, expires_at FROM downbeat.run WHERE task_name = 'ticker'")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    runs[0]
}

/// Each scheduled request that made no run: schedule, due time, the run it names, and why.
async fn no_runs(pool: &PgPool) -> Vec<(String, DateTime<Utc>, Uuid, String)> {
    sqlx::query_as(
        "SELECT schedule, due_at, run_id, skipped_because FROM downbeat.occurrence_without_run ORDER BY schedule, due_at",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Moves the run's expiry into the past, sweeps with this definition, and returns how it ended and
/// whether quietly.
async fn expire<S>(pool: &PgPool, definition: downbeat::Definition<S>, run: Uuid) -> (String, bool) {
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1")
        .bind(run)
        .execute(pool)
        .await
        .unwrap();
    let engine = measure::Engine::new(definition).unwrap();
    assert_eq!(engine.sweep(pool).await, Vec::<String>::new());
    sqlx::query_as("SELECT status, expired_quietly FROM downbeat.run_history WHERE run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

// Rule 5.2: a schedule's next occurrence takes over its queued run, keeping the higher priority but
// not the run's own due time and expiry.
#[tokio::test]
async fn a_scheduled_occurrence_that_takes_over_a_run_keeps_the_higher_priority() {
    let database = Database::fresh().await;
    measure::register_schedules(&database.pool, definition_for(ScheduleGroup::Ticker)).await.unwrap();
    let fire = || measure::fire_due_schedules(&database.pool, definition_for(ScheduleGroup::Ticker));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();
    let (first, ..) = the_ticker_run(&database.pool).await;
    sqlx::query(
        "UPDATE downbeat.run SET priority = 9, due_at = now() - interval '1 hour', expires_at = now() + interval '2 hours'
          WHERE run_id = $1",
    )
    .bind(first)
    .execute(&database.pool)
    .await
    .unwrap();

    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();
    let (run, priority, due_at, expires_at) = the_ticker_run(&database.pool).await;
    assert_eq!((run, priority), (first, 9), "the second occurrence took over the queued run, keeping its priority");
    let second = Utc::now() - chrono::TimeDelta::minutes(1);
    assert!(due_at > second, "the run is due at the second occurrence, not an hour before: {due_at}");
    assert_eq!(expires_at, Some(due_at + chrono::TimeDelta::seconds(1)), "and expires one interval after it");
}

// Rule 5.2 and 5.5, one schedule: its next occurrence takes over its queued run. The run is due
// at the later occurrence and expires one interval after it, still quietly; the earlier
// occurrence is the one recorded as having made no run.
#[tokio::test]
async fn a_schedule_s_next_occurrence_takes_over_its_queued_run() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    database.hold("ticker").await;
    measure::register_schedules(pool, definition_for(ScheduleGroup::Ticker)).await.unwrap();
    let fire = || measure::fire_due_schedules(pool, definition_for(ScheduleGroup::Ticker));

    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();
    let (run, _, first_due, first_expiry) = the_ticker_run(pool).await;
    assert_eq!(first_expiry, Some(first_due + chrono::TimeDelta::seconds(1)));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();

    let (taken, _, due_at, expires_at) = the_ticker_run(pool).await;
    assert_eq!(taken, run, "the second occurrence joined the queued run");
    assert!(due_at > first_due, "the run is the later occurrence's: {due_at}, first {first_due}");
    assert_eq!(expires_at, Some(due_at + chrono::TimeDelta::seconds(1)), "one interval after the later occurrence");
    assert_eq!(no_runs(pool).await, vec![("ticker".to_owned(), first_due, run, "taken_over".to_owned())]);
    let ended = expire(pool, definition_for(ScheduleGroup::Ticker), run).await;
    assert_eq!(ended, ("expired".to_owned(), true), "an `every` run still expires quietly");
}

/// The test product with the schedules that fire all day, among them the four midnight schedules
/// of `has_a_schedule_window`, which share its one kind of work for a date.
fn firing() -> downbeat::Definition<AppState> {
    definition_for(ScheduleGroup::Firing)
}

/// Makes only these schedules due, as if they had missed the last day, so the next firing makes
/// or joins today's midnight run.
async fn due_today(pool: &PgPool, schedules: &[&str]) {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> ALL($1)")
        .bind(schedules)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '1 day'
          WHERE schedule = ANY($1)",
    )
    .bind(schedules)
    .execute(pool)
    .await
    .unwrap();
}

/// Fires only `schedule`, for today's midnight occurrence.
async fn fire_today(pool: &PgPool, schedule: &str) {
    due_today(pool, &[schedule]).await;
    measure::fire_due_schedules(pool, firing()).await.unwrap();
}

/// A run's id, schedule, due time, whether it waits for a later start, and its expiry.
type WindowRun = (Uuid, Option<String>, DateTime<Utc>, bool, Option<DateTime<Utc>>);

/// The one unfinished run of `has_a_schedule_window`.
async fn the_window_run(pool: &PgPool) -> WindowRun {
    let runs: Vec<WindowRun> = sqlx::query_as(
        "SELECT run_id, schedule, due_at, run_at > now(), expires_at FROM downbeat.run
          WHERE task_name = 'has_a_schedule_window'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    runs[0].clone()
}

/// Today's midnight, when the `has_a_schedule_window` schedules fire, and the last second of today,
/// their `start_by`. The definition's zone is UTC.
fn today_s_window() -> (DateTime<Utc>, DateTime<Utc>) {
    let today = Utc::now().date_naive();
    (today.and_time(NaiveTime::MIN).and_utc(), today.and_time(NaiveTime::from_hms_opt(23, 59, 59).unwrap()).and_utc())
}

// Rule 5.2 and 5.5, two schedules: a scheduled occurrence that joins a queued run another schedule
// started takes it over, with its own due time and window, and the earlier occurrence is the one
// that made no run, as the calendar shows.
#[tokio::test]
async fn a_scheduled_occurrence_that_joins_another_schedule_s_queued_run_takes_it_over() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, end_of_the_day) = today_s_window();

    fire_today(pool, "waits_for_the_evening").await;
    let (run, _, _, waits, expires_at) = the_window_run(pool).await;
    assert!(waits && expires_at.is_none(), "the first schedule's run waits for the evening and never expires");
    fire_today(pool, "starts_by_the_evening").await;

    let (taken, schedule, due_at, waits, expires_at) = the_window_run(pool).await;
    assert_eq!(taken, run, "the second schedule's occurrence joined the queued run");
    assert_eq!(schedule.as_deref(), Some("starts_by_the_evening"), "the run is the later occurrence's");
    assert_eq!(due_at, midnight);
    assert!(!waits, "it starts as the later schedule says, without waiting for the evening");
    assert_eq!(expires_at, Some(end_of_the_day), "and expires at the later schedule's start_by");
    let earlier = ("waits_for_the_evening".to_owned(), midnight, run, "taken_over".to_owned());
    assert_eq!(no_runs(pool).await, vec![earlier], "only the earlier occurrence made no run");

    // Finished, the run is on the calendar under the occurrence it now belongs to.
    assert_eq!(expire(pool, firing(), run).await.0, "expired");
    let rpc = local_rpc_with(&database, &["server"], ScheduleGroup::Firing, &[]).await;
    let calendar = rpc.call::<CalendarDay>(Request::CalendarGet { date: Some(midnight.date_naive()) }).await;
    let became = |schedule: &str| {
        let entry = calendar.entries.iter().find(|entry| entry.schedule == schedule && entry.at == midnight);
        entry.and_then(|entry| entry.run.clone()).unwrap_or_else(|| panic!("{schedule}: {calendar:?}"))
    };
    let earlier = became("waits_for_the_evening");
    assert_eq!((earlier.run_id, earlier.status), (run, RunStatus::Skipped), "{earlier:?}");
    assert!(
        earlier.reason.contains("starts_by_the_evening") && earlier.reason.contains("00:00"),
        "the reason names the occurrence that took the run over: {}",
        earlier.reason
    );
    let later = became("starts_by_the_evening");
    assert_eq!((later.run_id, later.status), (run, RunStatus::Expired), "{later:?}");
}

// Rule 5.2: after a take-over, whether the run's expiry needs attention follows the schedule
// that took it over, quiet or not.
#[tokio::test]
async fn a_run_taken_over_expires_as_the_later_schedule_says() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();

    for (first, later, quietly) in [
        ("starts_by_the_evening_quietly", "starts_by_the_evening", false),
        ("starts_by_the_evening", "starts_by_the_evening_quietly", true),
    ] {
        fire_today(pool, first).await;
        fire_today(pool, later).await;
        let (run, schedule, ..) = the_window_run(pool).await;
        assert_eq!(schedule.as_deref(), Some(later));
        assert_eq!(expire(pool, firing(), run).await, ("expired".to_owned(), quietly), "{first} then {later}");
    }
}

// Rule 5.2: a scheduled occurrence that joins a run a person started merges into it as any
// request does, and is the one recorded as having made no run.
#[tokio::test]
async fn a_scheduled_occurrence_that_joins_a_person_s_run_merges_into_it() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, _) = today_s_window();
    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let started = client
        .start(downbeat_e2e::scheduling_tasks::has_a_schedule_window, ())
        .for_date(midnight.date_naive())
        .await
        .unwrap()
        .run_id();

    fire_today(pool, "starts_by_the_evening").await;
    let (run, schedule, due_at, _, expires_at) = the_window_run(pool).await;
    assert_eq!((run, schedule, expires_at), (started, None, None), "the run stays the person's, with no expiry");
    assert!(due_at > midnight, "it keeps the later due time, the start's: {due_at}");
    let joined = ("starts_by_the_evening".to_owned(), midnight, run, "joined".to_owned());
    assert_eq!(no_runs(pool).await, vec![joined]);
}

// Rule 5.2: a run already claimed, still being prepared, is not taken over: the occurrence that
// joins it merges into it as any request does.
#[tokio::test]
async fn a_scheduled_occurrence_that_joins_a_claimed_run_merges_into_it() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, _) = today_s_window();
    fire_today(pool, "starts_by_the_evening").await;
    let (run, ..) = the_window_run(pool).await;
    let claimed = measure::claim(pool, "default", &["has_a_schedule_window".to_owned()]).await.unwrap();
    assert_eq!(claimed.map(|(id, _)| id), Some(run));

    fire_today(pool, "starts_by_the_evening_quietly").await;
    let (joined, schedule, ..) = the_window_run(pool).await;
    assert_eq!(
        (joined, schedule.as_deref()),
        (run, Some("starts_by_the_evening")),
        "the claimed run keeps its schedule"
    );
    let joined = ("starts_by_the_evening_quietly".to_owned(), midnight, run, "joined".to_owned());
    assert_eq!(no_runs(pool).await, vec![joined]);
}

// Rule 5.2: only a later occurrence takes a run over. An earlier one, as when catching up after
// downtime fires it after a later occurrence's run is queued, joins the run as any request does.
#[tokio::test]
async fn an_earlier_occurrence_joins_a_queued_run_without_taking_it_over() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, _) = today_s_window();
    fire_today(pool, "starts_by_the_evening").await;
    let (run, ..) = the_window_run(pool).await;
    // As if the run were for an occurrence of 11:00, later than the one that joins it.
    let later = midnight + chrono::TimeDelta::hours(11);
    sqlx::query("UPDATE downbeat.run SET due_at = $2 WHERE run_id = $1")
        .bind(run)
        .bind(later)
        .execute(pool)
        .await
        .unwrap();

    fire_today(pool, "starts_by_the_evening_quietly").await;
    let (joined, schedule, due_at, ..) = the_window_run(pool).await;
    assert_eq!(
        (joined, schedule.as_deref(), due_at),
        (run, Some("starts_by_the_evening"), later),
        "the run keeps its schedule and its later due time"
    );
    let joined = ("starts_by_the_evening_quietly".to_owned(), midnight, run, "joined".to_owned());
    assert_eq!(no_runs(pool).await, vec![joined]);
}

/// The run's earliest start.
async fn run_at(pool: &PgPool, run: Uuid) -> DateTime<Utc> {
    sqlx::query_scalar("SELECT run_at FROM downbeat.run WHERE run_id = $1").bind(run).fetch_one(pool).await.unwrap()
}

// Rule 5.2: a take-over does not make a run that may already start wait again. A person's start
// joined a run waiting for its schedule's `not_before` and ended the wait; a later occurrence that
// takes the run over gives it its schedule, due time and expiry, but not its start.
#[tokio::test]
async fn a_take_over_keeps_the_start_a_person_s_join_brought_forward() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, end_of_the_day) = today_s_window();
    fire_today(pool, "waits_for_the_evening").await;
    let (run, _, _, waits, _) = the_window_run(pool).await;
    assert!(waits, "the run waits for the evening");
    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let started = client
        .start(downbeat_e2e::scheduling_tasks::has_a_schedule_window, ())
        .for_date(midnight.date_naive())
        .await
        .unwrap()
        .run_id();
    assert_eq!(started, run, "the person's start joined the scheduled run");
    let (.., waits, _) = the_window_run(pool).await;
    assert!(!waits, "and ended its wait");
    let started_at = run_at(pool, run).await;
    // The join made the run due when the person started it; as if that were before the later
    // occurrence was due.
    sqlx::query("UPDATE downbeat.run SET due_at = $2 WHERE run_id = $1")
        .bind(run)
        .bind(midnight)
        .execute(pool)
        .await
        .unwrap();

    fire_today(pool, "starts_by_the_evening").await;
    let (taken, schedule, due_at, waits, expires_at) = the_window_run(pool).await;
    assert_eq!(
        (taken, schedule.as_deref(), due_at, expires_at),
        (run, Some("starts_by_the_evening"), midnight, Some(end_of_the_day)),
        "the later occurrence took the run over"
    );
    assert!(!waits, "it still may start now");
    let now_at = run_at(pool, run).await;
    assert!(now_at <= started_at, "its start is not later than the person's: {now_at}, was {started_at}");
    let earlier = ("waits_for_the_evening".to_owned(), midnight, run, "taken_over".to_owned());
    assert_eq!(no_runs(pool).await, vec![earlier]);
}

/// Waits until this many statements of this test's database wait for a lock.
async fn waiting_for_a_lock(pool: &PgPool, count: i64) {
    let waiting = format!(
        "SELECT count(*) >= {count} FROM pg_stat_activity
          WHERE datname = current_database() AND wait_event_type = 'Lock'"
    );
    support::eventually(pool, &waiting, SOON).await;
}

// Rule 5.2 under concurrency: two schedules fire at once for the work a third one queued. The run's
// row lock makes them take it over one after the other, so there is one run, the last one's, and
// each earlier occurrence is recorded once.
#[tokio::test]
async fn two_schedules_firing_at_once_take_over_the_run_one_after_the_other() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, _) = today_s_window();
    fire_today(pool, "waits_for_the_evening").await;
    let (run, ..) = the_window_run(pool).await;

    // Each firing pass locks the due schedules it fires, so the second pass gets only the schedule
    // this test holds until the first pass has locked the other and waits for the run.
    let (one, other) = ("starts_by_the_evening", "starts_by_the_evening_quietly");
    due_today(pool, &[one, other]).await;
    let mut holds_the_run = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE run_id = $1 FOR UPDATE")
        .bind(run)
        .execute(&mut *holds_the_run)
        .await
        .unwrap();
    let mut holds_the_other = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.schedule_state WHERE schedule = $1 FOR UPDATE")
        .bind(other)
        .execute(&mut *holds_the_other)
        .await
        .unwrap();
    let pass = || {
        let pool = pool.clone();
        tokio::spawn(async move { measure::fire_due_schedules(&pool, firing()).await.unwrap() })
    };
    let first = pass();
    waiting_for_a_lock(pool, 1).await;
    holds_the_other.commit().await.unwrap();
    let second = pass();
    waiting_for_a_lock(pool, 2).await;
    holds_the_run.commit().await.unwrap();
    first.await.unwrap();
    second.await.unwrap();

    let (taken, schedule, ..) = the_window_run(pool).await;
    assert_eq!(taken, run, "one run");
    let last = schedule.expect("the run names a schedule");
    assert!([one, other].contains(&last.as_str()), "the run is one of the two later occurrences': {last}");
    let between = if last == one { other } else { one };
    let mut expected = vec![
        (between.to_owned(), midnight, run, "taken_over".to_owned()),
        ("waits_for_the_evening".to_owned(), midnight, run, "taken_over".to_owned()),
    ];
    expected.sort();
    assert_eq!(no_runs(pool).await, expected, "each occurrence before the last made no run, once");
}
