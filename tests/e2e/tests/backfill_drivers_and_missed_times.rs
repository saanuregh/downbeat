//! Schedule rules (spec section 8): missed occurrences under ten seconds old, and backfills
//! driven by two schedulers at once, ignoring overrides and passing over dates the job's rule turns
//! off.

use crate::support;

use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use downbeat::measure;
use downbeat::rpc::Request;
use downbeat::rpc::types::{BackfillRequest, Done};
use downbeat_e2e::definition;
use serde_json::Value;
use sqlx::PgPool;
use support::rpc::{Rpc, local_rpc_in};
use support::{App, Database, eventually};

fn date(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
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

async fn start_backfill(rpc: &Rpc, job: &str, from: &str, to: &str) -> i64 {
    let request = BackfillRequest::new(job, date(from), date(to));
    let started: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
    started.id.expect("a backfill's id")
}

async fn backfilled_dates(pool: &PgPool, job: &str) -> Vec<NaiveDate> {
    sqlx::query_scalar(
        "SELECT for_date FROM downbeat.run_history WHERE job_name = $1 AND started_by = 'backfill' ORDER BY created_at",
    )
    .bind(job)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn wait_done(pool: &PgPool, id: i64) {
    let sql = format!("SELECT state = 'done' FROM downbeat.backfill WHERE backfill_id = {id}");
    eventually(pool, &sql, Duration::from_secs(60)).await;
}

// 8.19: the driver locks the backfill row, so two schedulers never both start a date.
#[tokio::test]
async fn two_schedulers_driving_one_backfill_start_each_date_once() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let first = local_rpc_in(&database, "rules").await;
    let second = App::logging(&database, &["scheduler", "worker", "--queues", "default=2"], "rules");
    let third = App::logging(&database, &["scheduler"], "rules");
    second.wait_until_logged("scheduler started").await;
    third.wait_until_logged("scheduler started").await;

    // The 31sts of 2030: seven dates.
    let id = start_backfill(&first, "backfilled_day", "2030-01-01", "2030-12-31").await;
    wait_done(pool, id).await;

    let dates = backfilled_dates(pool, "backfilled_day").await;
    let expected: Vec<NaiveDate> =
        ["01", "03", "05", "07", "08", "10", "12"].iter().map(|month| date(&format!("2030-{month}-31"))).collect();
    assert_eq!(dates, expected, "each date started once, in order");
}

// 8.20: a backfill uses no dated overrides, and passes over a date the job's rule turns off.
#[tokio::test]
async fn a_backfill_ignores_overrides_and_passes_over_a_date_the_job_s_rule_turns_off() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let schedule = "early_days_but_the_second";
    // Turned off by an override, but the backfill still runs it.
    sqlx::query(
        "INSERT INTO downbeat.schedule_override (schedule, date, change, note, created_by)
         VALUES ($1, '2030-01-01', 'off', 'test', 'test')",
    )
    .bind(schedule)
    .execute(pool)
    .await
    .unwrap();
    let rpc = local_rpc_in(&database, "rules").await;

    let id = start_backfill(&rpc, "backfilled_early_day", "2030-01-01", "2030-01-06").await;
    wait_done(pool, id).await;

    let dates = backfilled_dates(pool, "backfilled_early_day").await;
    assert_eq!(dates, [date("2030-01-01"), date("2030-01-03")]);
}
