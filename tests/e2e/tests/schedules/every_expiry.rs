//! An `every` occurrence expires after one interval (spec section 8, rule 11), with a schedule that
//! runs only in the `hourly` environment.

use crate::support;

use chrono::{DateTime, TimeDelta, Timelike, Utc};
use downbeat::measure;
use downbeat_e2e::definition;
use support::Database;

// Rule 11 for `every` with no `expire_after`.
#[tokio::test]
async fn an_every_run_expires_after_one_interval() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, definition(), "hourly").await.unwrap();
    // Only `hourly_window` is due, as if it had missed the last ninety minutes.
    let watermark = Utc::now() - TimeDelta::minutes(90);
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> 'hourly_window'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $1 WHERE schedule = 'hourly_window'",
    )
    .bind(watermark)
    .execute(pool)
    .await
    .unwrap();
    measure::fire_due_schedules(pool, definition(), "hourly").await.unwrap();

    let runs: Vec<(DateTime<Utc>, Option<DateTime<Utc>>)> =
        sqlx::query_as("SELECT due_at, expires_at FROM downbeat.run WHERE schedule = 'hourly_window'")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let (due_at, expires_at) = runs[0];
    // Hourly from 00:00 to 23:00: the latest occurrence is on the hour.
    assert_eq!((due_at.minute(), due_at.second()), (0, 0), "{due_at}");
    assert!(due_at > watermark && due_at <= Utc::now(), "{due_at}");
    assert_eq!(expires_at, Some(due_at + TimeDelta::hours(1)), "one interval after the occurrence");
}
