//! A schedule's own window: stored on each run it makes when it fires, as
//! the run's expiry, with the `Firing` schedule group. A run that expires alerts
//! unless its entry or the schedule that made it says `.expire_quietly()`.

use downbeat::{InAppClient, measure};
use downbeat_e2e::scheduling_tasks::has_a_schedule_window;
use jiff::civil::Time;
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support::{utc_at, utc_midnight, utc_today};

use super::firing::{due_only, events, fire, firing, registered};

/// The run the schedule made: its id, due time and expiry.
async fn made_by(pool: &PgPool, schedule: &str) -> (Uuid, Timestamp, Option<Timestamp>) {
    let (id, due_at, expires_at): (Uuid, jiff_sqlx::Timestamp, Option<jiff_sqlx::Timestamp>) = sqlx::query_as(
        "SELECT run_id, due_at, expires_at FROM downbeat.run WHERE finished_at IS NULL AND schedule = $1",
    )
    .bind(schedule)
    .fetch_one(pool)
    .await
    .unwrap();
    (id, due_at.to_jiff(), expires_at.map(jiff_sqlx::Timestamp::to_jiff))
}

/// Moves the run's expiry into the past, sweeps, and returns how it ended and whether quietly.
async fn expire(pool: &PgPool, run: Uuid) -> (String, bool) {
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1")
        .bind(run)
        .execute(pool)
        .await
        .unwrap();
    let engine = measure::Engine::new(firing()).unwrap();
    assert_eq!(engine.sweep(pool).await, Vec::<String>::new());
    sqlx::query_as("SELECT status, expired_quietly FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Fires only `schedule`, as if it had missed the last day, so it makes today's midnight run.
async fn fire_today(pool: &PgPool, schedule: &str) -> (Uuid, Timestamp, Option<Timestamp>) {
    due_only(pool, &[schedule], Timestamp::now() - SignedDuration::from_hours(24)).await;
    fire(pool).await;
    made_by(pool, schedule).await
}

#[tokio::test]
async fn a_run_past_its_schedule_s_start_by_expires_and_alerts_unless_that_schedule_is_quiet() {
    let database = registered().await;
    let pool = &database.pool;
    let today = utc_today();
    let end_of_the_day = utc_at(today, Time::new(23, 59, 59, 0).unwrap());

    let (run, due_at, expires_at) = fire_today(pool, "has_a_schedule_window_starts_by_the_evening").await;
    assert_eq!(due_at, utc_midnight(today), "due at the occurrence");
    assert_eq!(expires_at, Some(end_of_the_day), "the schedule's start_by is the run's expiry");
    assert_eq!(expire(pool, run).await, ("expired".to_owned(), false), "a missed start alerts");

    let (run, _, expires_at) = fire_today(pool, "has_a_schedule_window_starts_by_the_evening_quietly").await;
    assert_eq!(expires_at, Some(end_of_the_day));
    assert_eq!(expire(pool, run).await, ("expired".to_owned(), true), "its schedule says .expire_quietly()");

    // Started by hand, the run names no schedule, so only its entry's setting counts.
    let client = InAppClient::connect(firing, &database.url).await.unwrap();
    let by_hand = client.start(has_a_schedule_window, ()).await.unwrap().run_id();
    assert_eq!(expire(pool, by_hand).await, ("expired".to_owned(), false));
}

#[tokio::test]
async fn catching_up_stops_at_an_occurrence_past_its_schedule_s_start_by() {
    let database = registered().await;
    let pool = &database.pool;
    // Missed since yesterday: today's midnight occurrence had to start by a second after it.
    due_only(pool, &["has_a_schedule_window_starts_by_midnight"], Timestamp::now() - SignedDuration::from_hours(24))
        .await;
    fire(pool).await;

    let runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL AND schedule = 'has_a_schedule_window_starts_by_midnight'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(runs, 0, "its latest start has passed, so the occurrence makes no run");
    let dropped = events(pool, "has_a_schedule_window_starts_by_midnight", "occurrences_dropped").await;
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0]["count"], 1, "{dropped:?}");
}
