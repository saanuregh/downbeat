//! Firing and registering schedules (spec section 8, rules 1 and 7–18, and 10.1), one engine step
//! at a time against a real database, with no app running, in the `firing` environment. A test
//! moves a schedule's watermark into the past to stand for missed time, then fires once.

use crate::support;

use std::time::Duration;

use chrono::{DateTime, NaiveDate, TimeDelta, Timelike, Utc};
use downbeat::measure;
use downbeat_e2e::definition;
use downbeat_e2e::scheduling_jobs::CROWD;
use serde_json::Value;
use sqlx::PgPool;
use support::Database;

const ENVIRONMENT: &str = "firing";

async fn registered() -> Database {
    let database = Database::fresh().await;
    measure::register_schedules(&database.pool, definition(), ENVIRONMENT).await.unwrap();
    database
}

async fn register(pool: &PgPool) {
    measure::register_schedules(pool, definition(), ENVIRONMENT).await.unwrap();
}

async fn fire(pool: &PgPool) {
    measure::fire_due_schedules(pool, definition(), ENVIRONMENT).await.unwrap();
}

/// Makes only these schedules due, each with this watermark.
async fn due_only(pool: &PgPool, schedules: &[&str], watermark: DateTime<Utc>) {
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> ALL($1)")
        .bind(schedules)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $2 WHERE schedule = ANY($1)")
        .bind(schedules)
        .bind(watermark)
        .execute(pool)
        .await
        .unwrap();
}

/// This many minutes ago, to the whole second. The definition's zone is UTC.
fn ago(minutes: i64) -> DateTime<Utc> {
    let at = Utc::now() - TimeDelta::minutes(minutes);
    DateTime::from_timestamp(at.timestamp(), 0).unwrap()
}

/// The latest ten-minute mark, the latest occurrence of the schedules that fire every ten
/// minutes. Waits first when now is within twenty seconds of a mark, so a test that fires soon
/// after, even on a loaded machine, sees the same latest occurrence.
async fn latest_mark() -> DateTime<Utc> {
    let now = Utc::now();
    let into = i64::from(now.minute() % 10) * 60 + i64::from(now.second());
    if !(20..=580).contains(&into) {
        tokio::time::sleep(std::time::Duration::from_secs(41)).await;
    }
    let now = Utc::now();
    let into = i64::from(now.minute() % 10) * 60 + i64::from(now.second());
    DateTime::from_timestamp(now.timestamp() - into, 0).unwrap()
}

/// Turns a schedule off on these dates, straight into the override table.
async fn turn_off(pool: &PgPool, schedule: &str, dates: &[NaiveDate]) {
    for date in dates {
        sqlx::query(
            "INSERT INTO downbeat.schedule_override (schedule, date, change, note, created_by)
             VALUES ($1, $2, 'off', 'test', 'test') ON CONFLICT DO NOTHING",
        )
        .bind(schedule)
        .bind(date)
        .execute(pool)
        .await
        .unwrap();
    }
}

/// The `due_at` and `expires_at` of each run a schedule created, in order.
async fn runs(pool: &PgPool, schedule: &str) -> Vec<(DateTime<Utc>, Option<DateTime<Utc>>)> {
    sqlx::query_as("SELECT due_at, expires_at FROM downbeat.run WHERE schedule = $1 ORDER BY due_at")
        .bind(schedule)
        .fetch_all(pool)
        .await
        .unwrap()
}

/// The details of the events of this kind recorded for a schedule.
async fn events(pool: &PgPool, schedule: &str, event: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT detail FROM downbeat.audit WHERE action = 'event' AND schedule = $1 AND detail->>'event' = $2 ORDER BY audit_id",
    )
    .bind(schedule)
    .bind(event)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// A column of the schedule's state, in seconds after the database's now; `None` when null.
async fn seconds_from_now(pool: &PgPool, schedule: &str, column: &str) -> Option<f64> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT extract(epoch FROM {column} - now())::float8 FROM downbeat.schedule_state WHERE schedule = $1"
    )))
    .bind(schedule)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn state(pool: &PgPool, schedule: &str) -> (DateTime<Utc>, Option<DateTime<Utc>>) {
    sqlx::query_as("SELECT watermark, next_due_at FROM downbeat.schedule_state WHERE schedule = $1")
        .bind(schedule)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn instant(value: &Value) -> DateTime<Utc> {
    value.as_str().unwrap().parse().unwrap()
}

fn close_to(seconds: Option<f64>, expected: f64) -> bool {
    seconds.is_some_and(|seconds| (seconds - expected).abs() < 3.0)
}

// Rule 1.
#[tokio::test]
async fn an_override_takes_precedence_over_a_day_rule() {
    let database = registered().await;
    let pool = &database.pool;
    let watermark = ago(60);
    due_only(pool, &["ruled_normal"], watermark).await;
    turn_off(pool, "ruled_normal", &[watermark.date_naive(), Utc::now().date_naive()]).await;
    fire(pool).await;
    assert!(runs(pool, "ruled_normal").await.is_empty(), "the override turns off what the day rule keeps");

    sqlx::query("DELETE FROM downbeat.schedule_override").execute(pool).await.unwrap();
    due_only(pool, &["ruled_normal"], ago(60)).await;
    fire(pool).await;
    assert_eq!(runs(pool, "ruled_normal").await.len(), 1, "without the override the day rule's day is normal");
}

// Rule 18.
#[tokio::test]
async fn removing_an_override_never_fires_a_time_before_the_watermark() {
    let database = registered().await;
    let pool = &database.pool;
    latest_mark().await;
    let watermark = ago(60);
    due_only(pool, &["every_ten_minutes"], watermark).await;
    turn_off(pool, "every_ten_minutes", &[watermark.date_naive(), Utc::now().date_naive()]).await;
    fire(pool).await;
    assert!(runs(pool, "every_ten_minutes").await.is_empty());

    sqlx::query("DELETE FROM downbeat.schedule_override").execute(pool).await.unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = now() WHERE schedule = 'every_ten_minutes'")
        .execute(pool)
        .await
        .unwrap();
    fire(pool).await;
    assert!(runs(pool, "every_ten_minutes").await.is_empty(), "the times passed while off stay passed");
}

// Rule 11 for `daily_at` is a unit test of `CompiledSchedule::expiry`.

// Rules 8 and 11 for `expire_after`.
#[tokio::test]
async fn only_the_latest_missed_occurrence_creates_a_run_and_the_earlier_ones_are_reported_dropped() {
    let database = registered().await;
    let pool = &database.pool;
    let latest = latest_mark().await;
    // Every ten minutes: 50, 40, 30, 20 and 10 minutes before the latest mark, and the mark.
    due_only(pool, &["every_ten_minutes"], latest - TimeDelta::minutes(55)).await;
    fire(pool).await;

    assert_eq!(runs(pool, "every_ten_minutes").await, [(latest, Some(latest + TimeDelta::hours(1)))]);
    let dropped = events(pool, "every_ten_minutes", "occurrences_dropped").await;
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0]["count"], 5);
    assert_eq!(instant(&dropped[0]["first"]), latest - TimeDelta::minutes(50));
    assert_eq!(instant(&dropped[0]["last"]), latest - TimeDelta::minutes(10));
}

// Rule 8.
#[tokio::test]
async fn an_expired_latest_occurrence_creates_no_run_and_is_reported_with_the_dropped_ones() {
    let database = registered().await;
    let pool = &database.pool;
    let latest = latest_mark().await;
    // Its expiry is a minute, the shortest `check` allows, so the latest occurrence must be older.
    let late = (Utc::now() - latest).to_std().unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(65).saturating_sub(late)).await;
    due_only(pool, &["missed_and_expired"], latest - TimeDelta::minutes(55)).await;
    fire(pool).await;

    assert!(runs(pool, "missed_and_expired").await.is_empty(), "over a minute late is past its one-minute expiry");
    let dropped = events(pool, "missed_and_expired", "occurrences_dropped").await;
    assert_eq!(dropped.len(), 1, "{dropped:?}");
    assert_eq!(dropped[0]["count"], 6);
    assert_eq!(instant(&dropped[0]["last"]), latest);
}

// Rules 8 and 9.
#[tokio::test]
async fn a_paused_schedule_creates_no_run_and_its_watermark_still_moves_to_now() {
    let database = registered().await;
    let pool = &database.pool;
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, paused_by, note) VALUES ('schedule', 'every_ten_minutes', 'test', 'held')",
    )
    .execute(pool)
    .await
    .unwrap();
    due_only(pool, &["every_ten_minutes"], ago(60)).await;
    fire(pool).await;

    assert!(runs(pool, "every_ten_minutes").await.is_empty());
    assert!(events(pool, "every_ten_minutes", "occurrences_dropped").await.is_empty());
    assert!(close_to(seconds_from_now(pool, "every_ten_minutes", "watermark").await, 0.0));
}

// Rule 9.
#[tokio::test]
async fn after_firing_the_watermark_is_now_and_next_due_at_is_the_next_occurrence() {
    let database = registered().await;
    let pool = &database.pool;
    let latest = latest_mark().await;
    due_only(pool, &["every_ten_minutes", "never_fires"], ago(60)).await;
    let before = Utc::now();
    fire(pool).await;
    let after = Utc::now();

    let (watermark, next_due_at) = state(pool, "every_ten_minutes").await;
    assert!(watermark >= before - TimeDelta::seconds(1) && watermark <= after, "{watermark}");
    assert_eq!(next_due_at, Some(latest + TimeDelta::minutes(10)));
    let (_, never) = state(pool, "never_fires").await;
    assert_eq!(never, None, "a schedule with no occurrence ahead has no next_due_at");
}

// Rule 12, when firing and when registering.
#[tokio::test]
async fn the_watermark_never_moves_backwards() {
    let database = registered().await;
    let pool = &database.pool;
    let ahead = ago(-60);
    due_only(pool, &["never_fires"], ahead).await;
    fire(pool).await;
    assert_eq!(state(pool, "never_fires").await.0, ahead, "firing");

    sqlx::query(
        "UPDATE downbeat.schedule_state SET times_hash = 'an older hash', last_registered_at = now() - interval '1 hour'
          WHERE schedule = 'never_fires'",
    )
    .execute(pool)
    .await
    .unwrap();
    register(pool).await;
    assert_eq!(state(pool, "never_fires").await.0, ahead, "registering a stale, changed schedule");
}

// Rule 10, for a day rule.
#[tokio::test]
async fn a_failing_day_rule_raises_schedule_failed_and_is_tried_again_a_minute_later() {
    let database = registered().await;
    let pool = &database.pool;
    let watermark = ago(60);
    due_only(pool, &["day_rule_fails"], watermark).await;
    fire(pool).await;

    let failed = events(pool, "day_rule_fails", "schedule_failed").await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(failed[0]["error"].as_str().unwrap().contains("did not load"), "{failed:?}");
    assert!(close_to(seconds_from_now(pool, "day_rule_fails", "next_due_at").await, 60.0));
    assert_eq!(state(pool, "day_rule_fails").await.0, watermark, "the failed firing is rolled back");
}

// Rules 10 and 10.1, for a schedule input and a day rule that panic.
#[tokio::test]
async fn a_panicking_input_or_day_rule_costs_only_its_own_schedule() {
    let database = registered().await;
    let pool = &database.pool;
    due_only(pool, &["input_panics", "day_rule_panics", "every_ten_minutes"], ago(60)).await;
    fire(pool).await;

    assert_eq!(runs(pool, "every_ten_minutes").await.len(), 1, "the other schedule still fires");
    for schedule in ["input_panics", "day_rule_panics"] {
        assert!(runs(pool, schedule).await.is_empty(), "{schedule}");
        let failed = events(pool, schedule, "schedule_failed").await;
        assert_eq!(failed.len(), 1, "{schedule}: {failed:?}");
        assert!(failed[0]["error"].as_str().unwrap().contains("panicked"), "{schedule}: {failed:?}");
        assert!(close_to(seconds_from_now(pool, schedule, "next_due_at").await, 60.0), "{schedule}");
    }
}

// Rule 7.
#[tokio::test]
async fn one_poll_fires_every_due_schedule_a_batch_of_fifty_at_a_time() {
    let database = registered().await;
    let pool = &database.pool;
    let crowd: Vec<String> = (0..CROWD).map(|index| format!("crowd_{index:02}")).collect();
    let names: Vec<&str> = crowd.iter().map(String::as_str).collect();
    due_only(pool, &names, ago(1)).await;
    let still_due = || async {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM downbeat.schedule_state WHERE next_due_at IS NOT NULL AND next_due_at <= now()",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        count
    };
    // More are due than one batch of 50 holds; the next batch runs at once.
    assert_eq!(still_due().await, i64::try_from(CROWD).unwrap());
    fire(pool).await;
    assert_eq!(still_due().await, 0);
}

// Rule 13.
#[tokio::test]
async fn a_new_schedule_starts_with_its_watermark_and_next_due_at_at_now() {
    let database = registered().await;
    let pool = &database.pool;
    assert!(close_to(seconds_from_now(pool, "never_fires", "watermark").await, 0.0));
    assert!(close_to(seconds_from_now(pool, "never_fires", "next_due_at").await, 0.0));
}

// Rule 14.
#[tokio::test]
async fn a_schedule_registered_more_than_ten_minutes_ago_starts_again_from_now() {
    let database = registered().await;
    let pool = &database.pool;
    let watermark = ago(60);
    for (schedule, seen) in [("never_fires", "11 minutes"), ("all_day_every", "9 minutes")] {
        sqlx::query(
            "UPDATE downbeat.schedule_state SET watermark = $2, next_due_at = NULL, last_registered_at = now() - $3::interval
              WHERE schedule = $1",
        )
        .bind(schedule)
        .bind(watermark)
        .bind(seen)
        .execute(pool)
        .await
        .unwrap();
    }
    register(pool).await;
    assert!(close_to(seconds_from_now(pool, "never_fires", "watermark").await, 0.0), "stale");
    assert_eq!(state(pool, "all_day_every").await.0, watermark, "seen nine minutes ago");
}

// Rule 15.
#[tokio::test]
async fn a_schedule_whose_times_changed_starts_five_seconds_before_now_and_is_due_at_once() {
    let database = registered().await;
    let pool = &database.pool;
    let watermark = ago(60);
    sqlx::query("UPDATE downbeat.schedule_state SET watermark = $1, next_due_at = NULL WHERE schedule = ANY($2)")
        .bind(watermark)
        .bind(["never_fires", "all_day_every"])
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET times_hash = 'an older hash' WHERE schedule = 'never_fires'")
        .execute(pool)
        .await
        .unwrap();
    register(pool).await;

    assert!(close_to(seconds_from_now(pool, "never_fires", "watermark").await, -5.0), "changed");
    assert!(close_to(seconds_from_now(pool, "never_fires", "next_due_at").await, 0.0), "changed");
    assert_eq!(state(pool, "all_day_every").await, (watermark, None), "unchanged");
}

#[tokio::test]
async fn a_firing_pass_ends_even_when_firing_takes_longer_than_the_schedules_interval() {
    use std::sync::atomic::Ordering;
    // Firing 60 schedules takes about 1.8 s, longer than their one-second interval, so the first
    // ones fired are due again before the pass reaches the last.
    downbeat_e2e::measured::SLOW_SCHEDULES.store(60, Ordering::Relaxed);
    let database = Database::fresh().await;
    measure::register_schedules(&database.pool, definition(), "measured").await.unwrap();
    sqlx::query(
        "UPDATE downbeat.schedule_state SET watermark = now() - interval '2 seconds', next_due_at = now() - interval '1 second'
          WHERE schedule LIKE 'slow_every_second_%'",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let pass = measure::fire_due_schedules(&database.pool, definition(), "measured");
    tokio::time::timeout(std::time::Duration::from_secs(30), pass).await.expect("one firing pass ends").unwrap();
    let fired: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT schedule) FROM downbeat.run WHERE job_name = 'on_slow_schedules'")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(fired, 60, "every schedule due when the pass began fired");
}

// 8.7: firing skips a schedule row another transaction holds, rather than waiting for it.
#[tokio::test]
async fn a_schedule_locked_by_another_transaction_is_skipped_not_waited_on() {
    let database = Database::fresh().await;
    measure::register_schedules(&database.pool, definition(), "rules").await.unwrap();
    for statement in [
        "UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> 'ticks_unless_unchanged'",
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = now() - interval '3 seconds'
          WHERE schedule = 'ticks_unless_unchanged'",
    ] {
        sqlx::query(statement).execute(&database.pool).await.unwrap();
    }
    let state = async || -> (i64, Option<chrono::DateTime<chrono::Utc>>) {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM downbeat.run WHERE job_name = 'ticks_unless_unchanged'),
                    (SELECT watermark FROM downbeat.schedule_state WHERE schedule = 'ticks_unless_unchanged')",
        )
        .fetch_one(&database.pool)
        .await
        .unwrap()
    };
    let before = state().await;

    let mut holder = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.schedule_state WHERE schedule = 'ticks_unless_unchanged' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let fired = tokio::time::timeout(
        Duration::from_secs(5),
        measure::fire_due_schedules(&database.pool, definition(), "rules"),
    )
    .await;
    assert!(fired.is_ok(), "firing returned without waiting for the lock");
    fired.unwrap().unwrap();
    assert_eq!(state().await, before, "the locked schedule was left alone");

    holder.rollback().await.unwrap();
    measure::fire_due_schedules(&database.pool, definition(), "rules").await.unwrap();
    assert_eq!(state().await.0, 1, "once free, the schedule fires");
}

/// This many seconds ago, to the whole second.
fn seconds_ago(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(Utc::now().timestamp() - seconds, 0).unwrap()
}

// 8.8: of the earlier occurrences, only those more than ten seconds old are reported dropped.
#[tokio::test]
async fn missed_occurrences_under_ten_seconds_old_are_not_reported_dropped() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    measure::register_schedules(pool, definition(), "firing").await.unwrap();
    sqlx::query("UPDATE downbeat.schedule_state SET next_due_at = NULL WHERE schedule <> 'every_second'")
        .execute(pool)
        .await
        .unwrap();
    let watermark = seconds_ago(40);
    sqlx::query(
        "UPDATE downbeat.schedule_state SET next_due_at = now(), watermark = $1 WHERE schedule = 'every_second'",
    )
    .bind(watermark)
    .execute(pool)
    .await
    .unwrap();
    measure::fire_due_schedules(pool, definition(), "firing").await.unwrap();

    let due: Vec<DateTime<Utc>> = sqlx::query_scalar("SELECT due_at FROM downbeat.run WHERE schedule = 'every_second'")
        .fetch_all(pool)
        .await
        .unwrap();
    assert_eq!(due.len(), 1, "only the latest occurrence creates a run: {due:?}");
    let latest = due[0];
    let events: Vec<Value> = sqlx::query_scalar(
        "SELECT detail FROM downbeat.audit
          WHERE action = 'event' AND schedule = 'every_second' AND detail->>'event' = 'occurrences_dropped'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    let first: DateTime<Utc> = events[0]["first"].as_str().unwrap().parse().unwrap();
    let last: DateTime<Utc> = events[0]["last"].as_str().unwrap().parse().unwrap();
    assert_eq!(first, watermark + chrono::TimeDelta::seconds(1));
    // The occurrences of the last ten seconds before firing are dropped but not reported.
    let unreported = (latest - last).num_seconds();
    assert!((10..=12).contains(&unreported), "{last} is {unreported} s before the latest, {latest}: {}", events[0]);
    assert_eq!(events[0]["count"], (last - first).num_seconds() + 1, "{}", events[0]);
}
