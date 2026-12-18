//! A scheduled occurrence that asks for work another scheduled occurrence queued takes that run
//! over while it is still queued; any other join merges.

use crate::support;

use std::time::Duration;

use downbeat::rpc::methods;
use downbeat::rpc::types::RunStatus;
use downbeat::{InAppClient, measure};
use downbeat_e2e::*;
use jiff::civil::Time;
use jiff::{SignedDuration, Timestamp};
use jiff_sqlx::ToSqlx;
use sqlx::PgPool;
use support::rpc::local_rpc_with;
use support::{Database, SOON, utc_at, utc_date, utc_midnight, utc_today};
use uuid::Uuid;

/// A run's id, priority, due time and expiry.
type TickerRun = (Uuid, i16, Timestamp, Option<Timestamp>);

/// The one queued run of `ticker`.
async fn the_ticker_run(pool: &PgPool) -> TickerRun {
    let runs: Vec<(Uuid, i16, jiff_sqlx::Timestamp, Option<jiff_sqlx::Timestamp>)> =
        sqlx::query_as("SELECT run_id, priority, due_at, expires_at FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'ticker'")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let (id, priority, due_at, expires_at) = runs[0];
    (id, priority, due_at.to_jiff(), expires_at.map(jiff_sqlx::Timestamp::to_jiff))
}

/// Each scheduled request that made no run: schedule, due time, the run it names, and why.
pub(super) async fn no_runs(pool: &PgPool) -> Vec<(String, Timestamp, Uuid, String)> {
    let rows: Vec<(String, jiff_sqlx::Timestamp, Uuid, String)> = sqlx::query_as(
        "SELECT schedule, due_at, run_id, skipped_because FROM downbeat.occurrence_without_run ORDER BY schedule, due_at",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter().map(|(schedule, due_at, run_id, because)| (schedule, due_at.to_jiff(), run_id, because)).collect()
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
    sqlx::query_as("SELECT status, expired_quietly FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

// A schedule's next occurrence takes over its queued run, keeping the higher priority
// and never shrinking the run's expiry.
#[tokio::test]
async fn a_scheduled_occurrence_that_takes_over_a_run_keeps_the_higher_priority() {
    let database = Database::fresh().await;
    measure::register_schedules(&database.pool, definition_for(ScheduleGroup::Ticker)).await.unwrap();
    let fire = || measure::fire_due_schedules(&database.pool, definition_for(ScheduleGroup::Ticker));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();
    let (first, ..) = the_ticker_run(&database.pool).await;
    let far_expiry: jiff_sqlx::Timestamp = sqlx::query_scalar(
        "UPDATE downbeat.run SET priority = 9, due_at = now() - interval '1 hour', expires_at = now() + interval '2 hours'
          WHERE run_id = $1
        RETURNING expires_at",
    )
    .bind(first)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let far_expiry = far_expiry.to_jiff();

    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();
    let (run, priority, due_at, expires_at) = the_ticker_run(&database.pool).await;
    assert_eq!((run, priority), (first, 9), "the second occurrence took over the queued run, keeping its priority");
    let second = Timestamp::now() - SignedDuration::from_mins(1);
    assert!(due_at > second, "the run is due at the second occurrence, not an hour before: {due_at}");
    assert_eq!(expires_at, Some(far_expiry), "take-over never shrinks an existing later expiry");
}

// One schedule: its next occurrence takes over its queued run. The run is due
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
    assert_eq!(first_expiry, Some(first_due + SignedDuration::from_secs(1)));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    fire().await.unwrap();

    let (taken, _, due_at, expires_at) = the_ticker_run(pool).await;
    assert_eq!(taken, run, "the second occurrence joined the queued run");
    assert!(due_at > first_due, "the run is the later occurrence's: {due_at}, first {first_due}");
    assert_eq!(expires_at, Some(due_at + SignedDuration::from_secs(1)), "one interval after the later occurrence");
    assert_eq!(no_runs(pool).await, vec![("ticker".to_owned(), first_due, run, "taken_over".to_owned())]);
    let ended = expire(pool, definition_for(ScheduleGroup::Ticker), run).await;
    assert_eq!(ended, ("expired".to_owned(), true), "an `every` run still expires quietly");
}

/// The test product with the schedules that fire all day, among them the four midnight schedules
/// of `has_a_schedule_window`, which share its one kind of work for a date.
pub(super) fn firing() -> downbeat::Definition<AppState> {
    definition_for(ScheduleGroup::Firing)
}

/// Makes only these schedules due, as if they had missed the last day, so the next firing makes
/// or joins today's midnight run.
pub(super) async fn due_today(pool: &PgPool, schedules: &[&str]) {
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
pub(super) async fn fire_today(pool: &PgPool, schedule: &str) {
    due_today(pool, &[schedule]).await;
    measure::fire_due_schedules(pool, firing()).await.unwrap();
}

/// A run's id, schedule, due time, whether it waits for a later start, and its expiry.
type WindowRun = (Uuid, Option<String>, Timestamp, bool, Option<Timestamp>);
type WindowRunRow = (Uuid, Option<String>, jiff_sqlx::Timestamp, bool, Option<jiff_sqlx::Timestamp>);

/// The one unfinished run of `has_a_schedule_window`.
async fn the_window_run(pool: &PgPool) -> WindowRun {
    let runs: Vec<WindowRunRow> = sqlx::query_as(
        "SELECT run_id, schedule, due_at, run_at > now(), expires_at FROM downbeat.run
          WHERE finished_at IS NULL AND task_name = 'has_a_schedule_window'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let (id, schedule, due_at, waits, expires_at) = runs[0].clone();
    (id, schedule, due_at.to_jiff(), waits, expires_at.map(jiff_sqlx::Timestamp::to_jiff))
}

/// Today's midnight, when the `has_a_schedule_window` schedules fire, and the last second of today,
/// their `start_by`. The definition's zone is UTC.
fn today_s_window() -> (Timestamp, Timestamp) {
    let today = utc_today();
    (utc_midnight(today), utc_at(today, Time::new(23, 59, 59, 0).unwrap()))
}

// Two schedules: a scheduled occurrence that joins a queued run another schedule
// started takes it over, with its own due time and window, and the earlier occurrence is the one
// that made no run, as the calendar shows.
#[tokio::test]
async fn a_scheduled_occurrence_that_joins_another_schedule_s_queued_run_takes_it_over() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, _) = today_s_window();

    fire_today(pool, "has_a_schedule_window_at_midnight_without_a_window").await;
    let (run, _, _, waits, expires_at) = the_window_run(pool).await;
    let a_day_from_now = Timestamp::now() + SignedDuration::from_hours(24);
    assert!(
        !waits && expires_at > Some(a_day_from_now - SignedDuration::from_mins(1)),
        "the first schedule's run may start now and has its task's whole start_within: {expires_at:?}"
    );
    fire_today(pool, "has_a_schedule_window_starts_by_the_evening").await;

    let (taken, schedule, due_at, waits, kept_expiry) = the_window_run(pool).await;
    assert_eq!(taken, run, "the second schedule's occurrence joined the queued run");
    assert_eq!(
        schedule.as_deref(),
        Some("has_a_schedule_window_starts_by_the_evening"),
        "the run is the later occurrence's"
    );
    assert_eq!(due_at, midnight);
    assert!(!waits, "it still may start now");
    assert_eq!(kept_expiry, expires_at, "take-over keeps the later expiry");
    let earlier =
        ("has_a_schedule_window_at_midnight_without_a_window".to_owned(), midnight, run, "taken_over".to_owned());
    assert_eq!(no_runs(pool).await, vec![earlier], "only the earlier occurrence made no run");

    // Finished, the run is on the calendar under the occurrence it now belongs to.
    assert_eq!(expire(pool, firing(), run).await.0, "expired");
    let rpc = local_rpc_with(&database, &["server"], ScheduleGroup::Firing, &[]).await;
    let calendar = rpc.call(methods::CalendarGet { date: Some(utc_date(midnight)) }).await;
    let became = |schedule: &str| {
        let entry = calendar.entries.iter().find(|entry| entry.schedule == schedule && entry.at == midnight);
        entry.and_then(|entry| entry.run.clone()).unwrap_or_else(|| panic!("{schedule}: {calendar:?}"))
    };
    let earlier = became("has_a_schedule_window_at_midnight_without_a_window");
    assert_eq!((earlier.run_id, earlier.status), (run, RunStatus::Skipped), "{earlier:?}");
    assert!(
        earlier.reason.contains("has_a_schedule_window_starts_by_the_evening") && earlier.reason.contains("00:00"),
        "the reason names the occurrence that took the run over: {}",
        earlier.reason
    );
    let later = became("has_a_schedule_window_starts_by_the_evening");
    assert_eq!((later.run_id, later.status), (run, RunStatus::Expired), "{later:?}");
}

// A loud schedule may take over a quiet run, upgrading alerting, while a quiet schedule
// joins a loud run without taking it over or silencing its expiry.
#[tokio::test]
async fn a_quiet_schedule_joins_a_loud_run_while_a_loud_schedule_takes_over_a_quiet_run() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, end_of_the_day) = today_s_window();

    // Quiet -> loud: loud takes over.
    fire_today(pool, "has_a_schedule_window_starts_by_the_evening_quietly").await;
    fire_today(pool, "has_a_schedule_window_starts_by_the_evening").await;
    let (run, schedule, ..) = the_window_run(pool).await;
    assert_eq!(schedule.as_deref(), Some("has_a_schedule_window_starts_by_the_evening"));
    assert_eq!(
        no_runs(pool).await,
        vec![(
            "has_a_schedule_window_starts_by_the_evening_quietly".to_owned(),
            midnight,
            run,
            "taken_over".to_owned()
        )]
    );
    assert_eq!(expire(pool, firing(), run).await, ("expired".to_owned(), false));

    sqlx::query("DELETE FROM downbeat.occurrence_without_run").execute(pool).await.unwrap();

    // Loud -> quiet: quiet joins instead, preserving the loud schedule, its due_at, and its expiry.
    fire_today(pool, "has_a_schedule_window_starts_by_the_evening").await;
    let (loud_run, _, loud_due_at, _, loud_expiry) = the_window_run(pool).await;
    assert_eq!((loud_due_at, loud_expiry), (midnight, Some(end_of_the_day)));
    // Move the loud run's due_at earlier so the quiet occurrence is strictly later.
    let earlier_due = midnight - SignedDuration::from_mins(5);
    sqlx::query("UPDATE downbeat.run SET due_at = $2 WHERE run_id = $1")
        .bind(loud_run)
        .bind(earlier_due.to_sqlx())
        .execute(pool)
        .await
        .unwrap();

    fire_today(pool, "has_a_schedule_window_starts_by_the_evening_quietly").await;
    let (kept_run, schedule, due_at, _, expires_at) = the_window_run(pool).await;
    assert_eq!(kept_run, loud_run);
    assert_eq!(
        schedule.as_deref(),
        Some("has_a_schedule_window_starts_by_the_evening"),
        "loud schedule keeps ownership"
    );
    assert_eq!(due_at, earlier_due, "loud schedule's due_at stays linked for the calendar");
    assert_eq!(expires_at, Some(end_of_the_day));
    assert_eq!(
        no_runs(pool).await,
        vec![(
            "has_a_schedule_window_starts_by_the_evening_quietly".to_owned(),
            midnight,
            loud_run,
            "joined".to_owned()
        )]
    );
    assert_eq!(expire(pool, firing(), loud_run).await, ("expired".to_owned(), false));
}

// A scheduled occurrence that joins a run a person started merges into it as any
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
        .for_date(utc_date(midnight))
        .await
        .unwrap()
        .run_id();

    fire_today(pool, "has_a_schedule_window_starts_by_the_evening").await;
    let (run, schedule, due_at, _, expires_at) = the_window_run(pool).await;
    assert_eq!((run, schedule), (started, None), "the run stays the person's");
    assert!(expires_at > Some(Timestamp::now() + SignedDuration::from_hours(23)), "it keeps its own expiry");
    assert!(due_at > midnight, "it keeps the later due time, the start's: {due_at}");
    let joined = ("has_a_schedule_window_starts_by_the_evening".to_owned(), midnight, run, "joined".to_owned());
    assert_eq!(no_runs(pool).await, vec![joined]);
}

// Only a later occurrence takes a run over. An earlier one, as when catching up after
// downtime fires it after a later occurrence's run is queued, joins the run as any request does.
#[tokio::test]
async fn an_earlier_occurrence_joins_a_queued_run_without_taking_it_over() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, _) = today_s_window();
    fire_today(pool, "has_a_schedule_window_starts_by_the_evening").await;
    let (run, ..) = the_window_run(pool).await;
    // As if the run were for an occurrence of 11:00, later than the one that joins it.
    let later = midnight + SignedDuration::from_hours(11);
    sqlx::query("UPDATE downbeat.run SET due_at = $2 WHERE run_id = $1")
        .bind(run)
        .bind(later.to_sqlx())
        .execute(pool)
        .await
        .unwrap();

    fire_today(pool, "has_a_schedule_window_at_midnight_without_a_window").await;
    let (joined, schedule, due_at, ..) = the_window_run(pool).await;
    assert_eq!(
        (joined, schedule.as_deref(), due_at),
        (run, Some("has_a_schedule_window_starts_by_the_evening"), later),
        "the run keeps its schedule and its later due time"
    );
    let joined = ("has_a_schedule_window_at_midnight_without_a_window".to_owned(), midnight, run, "joined".to_owned());
    assert_eq!(no_runs(pool).await, vec![joined]);
}

/// Waits until this many statements of this test's database wait for a lock.
async fn waiting_for_a_lock(pool: &PgPool, count: i64) {
    let waiting = format!(
        "SELECT count(*) >= {count} FROM pg_stat_activity
          WHERE datname = current_database() AND wait_event_type = 'Lock'"
    );
    support::eventually(pool, &waiting, SOON).await;
}

// Two schedules fire at once for the work a third one queued. The run's
// row lock makes them take it over one after the other, so there is one run, the last one's, and
// each earlier occurrence is recorded once.
#[tokio::test]
async fn two_schedules_firing_at_once_take_over_the_run_one_after_the_other() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, _) = today_s_window();
    fire_today(pool, "has_a_schedule_window_at_midnight_without_a_window").await;
    let (run, ..) = the_window_run(pool).await;

    // Each firing pass locks the due schedules it fires, so the second pass gets only the schedule
    // this test holds until the first pass has locked the other and waits for the run.
    let (one, other) =
        ("has_a_schedule_window_starts_by_the_evening", "has_a_schedule_window_starts_by_the_evening_quietly");
    due_today(pool, &[one, other]).await;
    let mut holds_the_run = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1 FOR UPDATE")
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
    // Under monotonic loud-beats-quiet take-over, the loud schedule always owns the run regardless
    // of lock order: the quiet schedule is either `taken_over` (if it ran first) or `joined` (if
    // the loud schedule ran first).
    assert_eq!(schedule.as_deref(), Some(one), "loud schedule owns the run regardless of arrival order");
    let recorded = no_runs(pool).await;
    assert_eq!(recorded.len(), 2, "each other occurrence recorded once: {recorded:?}");
    assert!(recorded.contains(&(
        "has_a_schedule_window_at_midnight_without_a_window".to_owned(),
        midnight,
        run,
        "taken_over".to_owned()
    )));
    assert!(
        recorded.contains(&(other.to_owned(), midnight, run, "joined".to_owned()))
            || recorded.contains(&(other.to_owned(), midnight, run, "taken_over".to_owned())),
        "quiet schedule joined or was taken over: {recorded:?}"
    );
}

// Same-work join from a non-schedule start must preserve a scheduled run's `due_at` so calendar
// lookups by `(schedule, due_at)` stay linked.
#[tokio::test]
async fn a_manual_start_joining_a_scheduled_run_preserves_its_due_at() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, _) = today_s_window();
    fire_today(pool, "has_a_schedule_window_starts_by_the_evening").await;
    let (run, ..) = the_window_run(pool).await;
    let earlier_due = midnight - SignedDuration::from_mins(5);
    sqlx::query("UPDATE downbeat.run SET due_at = $2 WHERE run_id = $1")
        .bind(run)
        .bind(earlier_due.to_sqlx())
        .execute(pool)
        .await
        .unwrap();

    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let joined = client
        .start(downbeat_e2e::scheduling_tasks::has_a_schedule_window, ())
        .for_date(utc_date(midnight))
        .await
        .unwrap()
        .run_id();
    assert_eq!(joined, run, "the manual start joined the queued scheduled run");

    let (kept_run, schedule, due_at, ..) = the_window_run(pool).await;
    assert_eq!(kept_run, run);
    assert_eq!(schedule.as_deref(), Some("has_a_schedule_window_starts_by_the_evening"));
    assert_eq!(due_at, earlier_due, "manual join must not overwrite a scheduled run's due_at");
}

// A run already claimed, still being prepared (`running`, `calls = 0`), is not taken over: a later
// occurrence that joins it leaves it its schedule and its `due_at`.
#[tokio::test]
async fn a_scheduled_occurrence_that_joins_a_claimed_run_merges_into_it() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, firing()).await.unwrap();
    let (midnight, _) = today_s_window();
    fire_today(pool, "has_a_schedule_window_starts_by_the_evening").await;
    let (run, ..) = the_window_run(pool).await;
    let earlier_due = midnight - SignedDuration::from_mins(5);
    sqlx::query("UPDATE downbeat.run SET due_at = $2 WHERE run_id = $1")
        .bind(run)
        .bind(earlier_due.to_sqlx())
        .execute(pool)
        .await
        .unwrap();
    let claimed = measure::claim(pool, "default", &["has_a_schedule_window".to_owned()]).await.unwrap();
    assert_eq!(claimed.map(|(id, _)| id), Some(run));

    fire_today(pool, "has_a_schedule_window_at_midnight_without_a_window").await;
    let (joined, schedule, due_at, ..) = the_window_run(pool).await;
    assert_eq!(
        (joined, schedule.as_deref(), due_at),
        (run, Some("has_a_schedule_window_starts_by_the_evening"), earlier_due),
        "a claimed run keeps both its schedule and its due_at"
    );
    assert_eq!(
        no_runs(pool).await,
        vec![("has_a_schedule_window_at_midnight_without_a_window".to_owned(), midnight, run, "joined".to_owned())]
    );
}
