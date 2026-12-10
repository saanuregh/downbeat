//! An `every` occurrence expires after one interval (spec section 8, rule 11), with a schedule that
//! exists only in the `Hourly` schedule group.

use crate::support;

use chrono::{DateTime, TimeDelta, Timelike, Utc};
use downbeat::measure;
use downbeat_e2e::{ScheduleGroup, definition_for};
use support::Database;
use uuid::Uuid;

// Rule 11 for `every`.
#[tokio::test]
async fn an_every_run_expires_after_one_interval() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, definition_for(ScheduleGroup::Hourly)).await.unwrap();
    // Only `every_hour` is due, as if it had missed the last ninety minutes.
    let watermark = Utc::now() - TimeDelta::minutes(90);
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> 'every_hour'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $1 WHERE schedule = 'every_hour'")
        .bind(watermark)
        .execute(pool)
        .await
        .unwrap();
    measure::fire_due_schedules(pool, definition_for(ScheduleGroup::Hourly)).await.unwrap();

    let runs: Vec<(Uuid, DateTime<Utc>, Option<DateTime<Utc>>)> =
        sqlx::query_as("SELECT run_id, due_at, expires_at FROM downbeat.run WHERE schedule = 'every_hour'")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let (run, due_at, expires_at) = runs[0];
    // Hourly from local midnight: the latest occurrence is on the hour.
    assert_eq!((due_at.minute(), due_at.second()), (0, 0), "{due_at}");
    assert!(due_at > watermark && due_at <= Utc::now(), "{due_at}");
    assert_eq!(expires_at, Some(due_at + TimeDelta::hours(1)), "one interval after the occurrence");

    // Not started within the interval, it expires without an alert.
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1")
        .bind(run)
        .execute(pool)
        .await
        .unwrap();
    let engine = measure::Engine::new(definition_for(ScheduleGroup::Hourly)).unwrap();
    assert_eq!(engine.sweep(pool).await, Vec::<String>::new());
    let ended: (String, bool) =
        sqlx::query_as("SELECT status, expired_quietly FROM downbeat.run_history WHERE run_id = $1")
            .bind(run)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(ended, ("expired".to_owned(), true));
}
