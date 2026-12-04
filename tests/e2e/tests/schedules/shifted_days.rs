//! A shifted day moves the window, and an `every` occurrence expires after one interval (spec
//! section 8, rules 4 and 11), with a schedule that runs only in the `rules` environment.

use crate::support;

use chrono::{DateTime, TimeDelta, Timelike, Utc};
use downbeat::measure;
use downbeat_e2e::definition;
use support::Database;

// Rule 4 for a day rule's `Shifted`, and rule 11 for `every` with no `expire_after`.
#[tokio::test]
async fn a_shifted_day_moves_the_window_and_an_every_run_expires_after_one_interval() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, definition(), "shifting").await.unwrap();
    // Only `shifted_window` is due, as if it had missed the last ninety minutes.
    let watermark = Utc::now() - TimeDelta::minutes(90);
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> 'shifted_window'")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $1 WHERE schedule = 'shifted_window'",
    )
    .bind(watermark)
    .execute(pool)
    .await
    .unwrap();
    measure::fire_due_schedules(pool, definition(), "shifting").await.unwrap();

    let runs: Vec<(DateTime<Utc>, Option<DateTime<Utc>>)> =
        sqlx::query_as("SELECT due_at, expires_at FROM downbeat.run WHERE schedule = 'shifted_window'")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let (due_at, expires_at) = runs[0];
    // Hourly from 00:00 to 23:00, moved half an hour later: the latest occurrence is at half past.
    assert_eq!((due_at.minute(), due_at.second()), (30, 0), "{due_at}");
    assert!(due_at > watermark && due_at <= Utc::now(), "{due_at}");
    assert_eq!(expires_at, Some(due_at + TimeDelta::hours(1)), "one interval after the occurrence");
}
