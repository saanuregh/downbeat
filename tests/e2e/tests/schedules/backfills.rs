//! Backfills (spec section 8, rules 19 and 20): due now, never expiring and never joining, stopping
//! at an expired or failed date, and moving on at most every poll.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use std::time::Duration;

use downbeat::rpc::Request;
use downbeat::rpc::types::{BackfillRequest, Done, Started};
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use support::rpc::{Rpc, input, local_rpc_in};
use support::{Database, SOON, eventually, finished};
use uuid::Uuid;

fn date(text: &str) -> Date {
    text.parse().unwrap()
}

/// A backfill of `task` that takes each date's input and expiry from `schedule`.
async fn start_backfill(
    rpc: &Rpc,
    (task, schedule): (&str, &str),
    from: &str,
    to: &str,
    continue_on_failure: bool,
) -> i64 {
    let request = BackfillRequest::new(task, date(from), date(to)).schedule(schedule);
    let request = if continue_on_failure { request.continue_on_failure() } else { request };
    let started: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
    started.id.expect("a backfill's id")
}

const BACKFILLED_DAY: (&str, &str) = ("backfilled_day", "backfilled_on_the_31st");

/// The id of the backfill's run, once it has created one.
async fn backfill_run(pool: &PgPool) -> Uuid {
    eventually(pool, "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE started_by = 'backfill')", SOON).await;
    sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE started_by = 'backfill'").fetch_one(pool).await.unwrap()
}

async fn backfill_state(pool: &PgPool, id: i64) -> (String, Option<String>) {
    sqlx::query_as("SELECT state, reason FROM downbeat.backfill WHERE backfill_id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn wait_for_state(pool: &PgPool, id: i64, state: &str) {
    let sql = format!("SELECT state = '{state}' FROM downbeat.backfill WHERE backfill_id = {id}");
    eventually(pool, &sql, SOON).await;
}

// Rule 20 (started_by, due now, no expiry, never joins, the chain's backfill id), then rule 19 for
// a cancelled run.
#[tokio::test]
async fn a_backfill_run_is_due_now_never_expires_and_never_joins_queued_work() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    database.hold("backfilled_day").await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let queued = rpc.start_task_with("backfilled_day", input(()).for_date(date("2030-01-31"))).await;
    assert!(matches!(queued, Started::New(_)), "{queued:?}");

    let id = start_backfill(&rpc, BACKFILLED_DAY, "2030-01-31", "2030-03-31", false).await;
    let run = backfill_run(pool).await;
    let (for_date, covered, due_in, expires_in, backfill_id): (
        Option<jiff_sqlx::Date>,
        bool,
        f64,
        Option<f64>,
        Option<i64>,
    ) = sqlx::query_as(
        "SELECT r.for_date, r.joins_queued_work, extract(epoch FROM r.due_at - r.created_at)::float8,
                extract(epoch FROM r.expires_at - r.created_at)::float8, c.backfill_id
           FROM downbeat.run r JOIN downbeat.chain c USING (chain_id) WHERE r.run_id = $1",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(for_date.map(jiff_sqlx::Date::to_jiff), Some(date("2030-01-31")));
    assert!(due_in.abs() < 1.0, "due when it was created, not at the occurrence: {due_in}");
    assert_eq!(expires_in, None, "a person asked for it, so the schedule's hour does not apply");
    assert_eq!(backfill_id, Some(id));
    assert!(!covered, "not covered by rule 1");
    assert_ne!(run, queued.run_id());
    let queued_runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE task_name = 'backfilled_day'")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(queued_runs, 2, "the backfill's run did not join the same work already queued");

    let _: Done = rpc.call(Request::RunsCancel { id: run, preview: false }).await;
    assert_eq!(finished(pool, run, SOON).await.status, "cancelled");
    wait_for_state(pool, id, "failed").await;
    let (_, reason) = backfill_state(pool, id).await;
    assert!(reason.as_deref().is_some_and(|reason| reason.contains("cancelled")), "{reason:?}");
}

// Rule 19 for an expired run. Backfill runs no longer expire (rule 20), so the test sets the
// expiry by hand.
#[tokio::test]
async fn a_backfill_stops_when_a_date_s_run_expires() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    database.hold("backfilled_day").await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let id = start_backfill(&rpc, BACKFILLED_DAY, "2030-01-31", "2030-03-31", false).await;
    let run = backfill_run(pool).await;
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1")
        .bind(run)
        .execute(pool)
        .await
        .unwrap();

    assert_eq!(finished(pool, run, SOON).await.status, "expired");
    wait_for_state(pool, id, "failed").await;
    let (_, reason) = backfill_state(pool, id).await;
    assert!(reason.as_deref().is_some_and(|reason| reason.contains("expired")), "{reason:?}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let later: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE task_name = 'backfilled_day'")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(later, 0, "no later date starts");
}

// Rule 20: an error starting a date makes the backfill failed.
#[tokio::test]
async fn an_error_starting_a_date_fails_the_backfill() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let id = start_backfill(&rpc, ("on_a_panicking_rule", "dates_rule_panics"), "2030-01-01", "2030-12-31", true).await;

    wait_for_state(pool, id, "failed").await;
    let (_, reason) = backfill_state(pool, id).await;
    assert!(reason.as_deref().is_some_and(|reason| reason.contains("panicked")), "{reason:?}");
    let runs: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE task_name = 'on_a_panicking_rule')
              + (SELECT count(*) FROM downbeat.run_history WHERE task_name = 'on_a_panicking_rule')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(runs, 0);
}

// Rule 19: the driver runs every poll (the test product's poll is 200 ms), so dates start at
// least about 200 ms apart. Timed loosely, because the processes share a busy machine.
#[tokio::test]
async fn a_backfill_moves_on_at_most_every_poll() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    // The 31sts of 2030: seven dates.
    let id = start_backfill(&rpc, BACKFILLED_DAY, "2030-01-01", "2030-12-31", false).await;
    eventually(
        pool,
        &format!("SELECT state = 'done' FROM downbeat.backfill WHERE backfill_id = {id}"),
        Duration::from_secs(60),
    )
    .await;

    let created: Vec<jiff_sqlx::Timestamp> = sqlx::query_scalar(
        "SELECT created_at FROM downbeat.run_history WHERE task_name = 'backfilled_day' ORDER BY created_at",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let created: Vec<Timestamp> = created.into_iter().map(jiff_sqlx::Timestamp::to_jiff).collect();
    assert_eq!(created.len(), 7);
    for pair in created.windows(2) {
        let gap = pair[1].duration_since(pair[0]);
        assert!(gap >= SignedDuration::from_millis(150), "dates started {gap} apart: {created:?}");
        assert!(gap <= SignedDuration::from_secs(10), "dates started {gap} apart: {created:?}");
    }
}

// Rolling deploy: an older server ignores running backfills for tasks or schedules it does not know
// rather than locking and permanently failing them.
#[tokio::test]
async fn a_server_leaves_running_backfills_for_unknown_tasks_and_schedules_alone() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let unknown_task: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, created_by)
         VALUES ('task_from_newer_build', '2030-01-01', '2030-01-02', '2030-01-01', 'test')
         RETURNING backfill_id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let unknown_schedule: i64 = sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, schedule, from_date, to_date, reached, created_by)
         VALUES ('backfilled_day', 'schedule_from_newer_build', '2030-01-31', '2030-01-31', '2030-01-31', 'test')
         RETURNING backfill_id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    // Drive a known backfill to completion so we know the server's backfill driver has polled.
    let known = start_backfill(&rpc, BACKFILLED_DAY, "2030-01-31", "2030-01-31", false).await;
    wait_for_state(pool, known, "done").await;

    for (label, id) in [("unknown task", unknown_task), ("unknown schedule", unknown_schedule)] {
        let (state, reason) = backfill_state(pool, id).await;
        assert_eq!(state, "running", "{label} backfill must stay running during rolling deploy; reason: {reason:?}");
        assert_eq!(reason, None, "{label} backfill must have no failure reason");
    }
}
