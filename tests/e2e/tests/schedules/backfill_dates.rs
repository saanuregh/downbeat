//! Backfills driven by two servers at once, ignoring overrides and passing over dates the task's
//! rule turns off.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use std::time::Duration;

use downbeat::rpc::methods;
use downbeat::rpc::types::{BackfillRequest, Done};
use jiff::civil::Date;
use sqlx::PgPool;
use support::rpc::{Rpc, local_rpc_in};
use support::{App, Database, date, eventually};

async fn start_backfill(rpc: &Rpc, task: &str, from: &str, to: &str) -> i64 {
    let request = BackfillRequest::new(task, date(from), date(to));
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    started.id.expect("a backfill's id")
}

async fn backfilled_dates(pool: &PgPool, task: &str) -> Vec<Date> {
    let rows: Vec<jiff_sqlx::Date> = sqlx::query_scalar(
        "SELECT for_date FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = $1 AND started_by = 'backfill' ORDER BY created_at",
    )
    .bind(task)
    .fetch_all(pool)
    .await
    .unwrap();
    rows.into_iter().map(jiff_sqlx::Date::to_jiff).collect()
}

async fn wait_done(pool: &PgPool, id: i64) {
    let sql = format!("SELECT state = 'done' FROM downbeat.backfill WHERE backfill_id = {id}");
    eventually(pool, &sql, Duration::from_secs(60)).await;
}

// 8.19: the driver locks the backfill row, so two servers never both start a date.
#[tokio::test]
async fn two_servers_driving_one_backfill_start_each_date_once() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let first = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let second = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Rules,
        &[("DOWNBEAT_QUEUES", "default=2")],
    );
    let third = App::logging(&database, &["server"], ScheduleGroup::Rules);
    second.wait_until_logged("server started").await;
    third.wait_until_logged("server started").await;

    // The 31sts of 2030: seven dates.
    let id = start_backfill(&first, "backfilled_day", "2030-01-01", "2030-12-31").await;
    wait_done(pool, id).await;

    let dates = backfilled_dates(pool, "backfilled_day").await;
    let expected: Vec<Date> =
        ["01", "03", "05", "07", "08", "10", "12"].iter().map(|month| date(&format!("2030-{month}-31"))).collect();
    assert_eq!(dates, expected, "each date started once, in order");
}

// 8.20: a backfill uses no dated overrides, and passes over a date the task's rule turns off.
#[tokio::test]
async fn a_backfill_ignores_overrides_and_passes_over_a_date_the_task_s_rule_turns_off() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let schedule = "backfilled_early_day_early_days_but_the_second";
    // Turned off by an override, but the backfill still runs it.
    sqlx::query(
        "INSERT INTO downbeat.schedule_override (schedule, date, note, created_by)
         VALUES ($1, '2030-01-01', 'test', 'test')",
    )
    .bind(schedule)
    .execute(pool)
    .await
    .unwrap();
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let id = start_backfill(&rpc, "backfilled_early_day", "2030-01-01", "2030-01-06").await;
    wait_done(pool, id).await;

    let dates = backfilled_dates(pool, "backfilled_early_day").await;
    assert_eq!(dates, [date("2030-01-01"), date("2030-01-03")]);
}

#[tokio::test]
async fn a_backfill_ending_on_date_max_finishes_once_instead_of_looping() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;

    let id = start_backfill(&rpc, "backfilled_day", "9999-12-30", "9999-12-31").await;
    wait_done(pool, id).await;

    let dates = backfilled_dates(pool, "backfilled_day").await;
    assert_eq!(dates, [date("9999-12-31")], "Date::MAX runs once and terminates the backfill");
}
