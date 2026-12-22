//! Backfills: due now, never expiring and never joining, stopping
//! at an expired or failed date, and moving on at most every poll.

use crate::support;

use downbeat_e2e::ScheduleGroup;
use std::time::Duration;

use downbeat::rpc::methods;
use downbeat::rpc::types::{BackfillRequest, Done, Started};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use support::rpc::{Rpc, fresh_local_rpc, input, local_rpc_in};
use support::{Database, SOON, date, eventually, finished};
use uuid::Uuid;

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
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    started.id.expect("a backfill's id")
}

const BACKFILLED_DAY: (&str, &str) = ("backfilled_day", "backfilled_day_backfilled_on_the_31st");

/// The id of the backfill's run, once it has created one.
async fn backfill_run(pool: &PgPool) -> Uuid {
    eventually(
        pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND started_by = 'backfill')",
        SOON,
    )
    .await;
    sqlx::query_scalar("SELECT run_id FROM downbeat.run WHERE finished_at IS NULL AND started_by = 'backfill'")
        .fetch_one(pool)
        .await
        .unwrap()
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

// A backfill's run is due now, expires only by its task's `start_within`, never joins and has its chain name the backfill. A
// cancelled run stops it.
#[tokio::test]
async fn a_backfill_run_is_due_now_and_never_joins_queued_work() {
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
    assert_eq!(expires_in, Some(86_400.0), "its task's start_within: the schedule's hour does not apply");
    assert_eq!(backfill_id, Some(id));
    assert!(!covered, "not covered by the same-work rule");
    assert_ne!(run, queued.run_id());
    let queued_runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL AND task_name = 'backfilled_day'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(queued_runs, 2, "the backfill's run did not join the same work already queued");

    let _: Done = rpc.call(methods::RunsCancel { id: run }).await;
    assert_eq!(finished(pool, run, SOON).await.status, "cancelled");
    wait_for_state(pool, id, "failed").await;
    let (_, reason) = backfill_state(pool, id).await;
    assert!(reason.as_deref().is_some_and(|reason| reason.contains("cancelled")), "{reason:?}");
}

// An expired run stops the backfill. Backfill runs have a day to start, so the test sets the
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
    // A backfill started after the failure starts its date in a later pass of the driver.
    start_backfill(&rpc, BACKFILLED_DAY, "2030-05-31", "2030-05-31", false).await;
    eventually(
        pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE task_name = 'backfilled_day' AND for_date = '2030-05-31')",
        SOON,
    )
    .await;
    let later: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.run
          WHERE finished_at IS NULL AND task_name = 'backfilled_day' AND for_date <> '2030-05-31'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(later, 0, "no later date starts");
}

// An error starting a date makes the backfill failed.
#[tokio::test]
async fn an_error_starting_a_date_fails_the_backfill() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let id = start_backfill(
        &rpc,
        ("on_a_panicking_rule", "on_a_panicking_rule_dates_rule_panics"),
        "2030-01-01",
        "2030-12-31",
        true,
    )
    .await;

    wait_for_state(pool, id, "failed").await;
    let (_, reason) = backfill_state(pool, id).await;
    assert!(reason.as_deref().is_some_and(|reason| reason.contains("panicked")), "{reason:?}");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE task_name = 'on_a_panicking_rule'")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
}

// A database error starting a date is a passing fault: the backfill stays running and tries again
// at the next poll, and the backfills after it still move on.
#[tokio::test]
async fn a_database_error_starting_a_date_leaves_the_backfill_running_and_the_others_move_on() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    for statement in [
        "CREATE FUNCTION refuse_a_date() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'the database refuses this date'; END $$",
        "CREATE TRIGGER refuse_a_date BEFORE INSERT ON downbeat.run FOR EACH ROW
         WHEN (NEW.task_name = 'backfilled_day' AND NEW.for_date = '2030-01-31') EXECUTE FUNCTION refuse_a_date()",
    ] {
        sqlx::query(statement).execute(pool).await.unwrap();
    }
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let refused = start_backfill(&rpc, BACKFILLED_DAY, "2030-01-31", "2030-01-31", false).await;
    let after_it = start_backfill(&rpc, BACKFILLED_DAY, "2030-03-31", "2030-03-31", false).await;

    wait_for_state(pool, after_it, "done").await;
    assert_eq!(backfill_state(pool, refused).await, ("running".to_owned(), None));

    sqlx::query("DROP TRIGGER refuse_a_date ON downbeat.run").execute(pool).await.unwrap();
    wait_for_state(pool, refused, "done").await;
}

// The driver runs every poll (the test product's poll is 200 ms), so dates start at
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
        "SELECT created_at FROM downbeat.run WHERE finished_at IS NOT NULL AND task_name = 'backfilled_day' ORDER BY created_at",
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
// rather than locking and permanently failing them, until nothing has moved one for a day.
#[tokio::test]
async fn a_server_leaves_running_backfills_for_unknown_tasks_and_schedules_alone_for_a_day() {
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

    // Created over a day ago: one nothing has moved since, and one whose date a newer build ran
    // an hour ago.
    let stalled = unknown_backfill_created_a_day_ago(pool, "2030-01-03").await;
    let moving = unknown_backfill_created_a_day_ago(pool, "2030-01-04").await;
    let chain = Uuid::new_v4();
    sqlx::query(
        "WITH c AS (INSERT INTO downbeat.chain (chain_id, pipeline, first_task, backfill_id)
                    VALUES ($1, 'newer', 'task_from_newer_build', $2))
         INSERT INTO downbeat.run (run_id, task_name, queue, priority, due_at, started_by, chain_id, created_at,
                                           status, reason, finished_at, for_date)
         VALUES ($3, 'task_from_newer_build', 'default', 0, now(), 'backfill', $1, now() - interval '2 hours',
                 'succeeded', 'Succeeded.', now() - interval '1 hour', '2030-01-01')",
    )
    .bind(chain)
    .bind(moving)
    .bind(Uuid::new_v4())
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE downbeat.backfill SET current_chain_id = $1 WHERE backfill_id = $2")
        .bind(chain)
        .bind(moving)
        .execute(pool)
        .await
        .unwrap();

    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    // Drive a known backfill to completion so we know the server's backfill driver has polled.
    let known = start_backfill(&rpc, BACKFILLED_DAY, "2030-01-31", "2030-01-31", false).await;
    wait_for_state(pool, known, "done").await;

    for (label, id) in
        [("unknown task", unknown_task), ("unknown schedule", unknown_schedule), ("moved an hour ago", moving)]
    {
        let (state, reason) = backfill_state(pool, id).await;
        assert_eq!(state, "running", "{label} backfill must stay running during rolling deploy; reason: {reason:?}");
        assert_eq!(reason, None, "{label} backfill must have no failure reason");
    }
    let (state, reason) = backfill_state(pool, stalled).await;
    assert_eq!(state, "failed");
    assert!(reason.as_deref().is_some_and(|reason| reason.contains("no running server has its task")), "{reason:?}");
}

/// A running backfill up to `to` of a task this build does not have, created a day and an hour ago.
async fn unknown_backfill_created_a_day_ago(pool: &PgPool, to: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO downbeat.backfill (task_name, from_date, to_date, reached, created_by, created_at)
         VALUES ('task_from_newer_build', '2030-01-01', $1::date, '2030-01-01', 'test', now() - interval '25 hours')
         RETURNING backfill_id",
    )
    .bind(to)
    .fetch_one(pool)
    .await
    .unwrap()
}

// A past date's `ready_by` has passed, so a backfill's not-ready call fails at once, as
// `failed_because = not_ready`, and the backfill stops there.
#[tokio::test]
async fn a_backfill_stops_at_a_past_date_still_not_ready_after_its_ready_by() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let request = BackfillRequest::new("waits_for_the_next_time", date("2026-01-01"), date("2026-01-03"));
    let started: Done = rpc.call(methods::BackfillsStart { request }).await;
    let id = started.id.expect("a backfill's id");

    wait_for_state(pool, id, "failed").await;
    let ended: Vec<(String, Option<String>, String)> = sqlx::query_as(
        "SELECT status, failed_because, reason FROM downbeat.run
          WHERE task_name = 'waits_for_the_next_time' AND started_by = 'backfill' ORDER BY created_at",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(ended.len(), 1, "it stops at the first date: {ended:?}");
    let (status, because, reason) = &ended[0];
    assert_eq!((status.as_str(), because.as_deref()), ("failed", Some("not_ready")), "{reason}");
    assert!(reason.starts_with("Still not ready at "), "{reason}");
}

#[tokio::test]
async fn a_backfill_goes_on_after_a_date_s_failed_step_was_retried_to_success() {
    let (database, rpc) = fresh_local_rpc().await;
    let pool = &database.pool;
    // Keeps the date's chain unfinished until the retry is over.
    database.hold("after_change").await;
    let day = date("2030-01-01");
    let request = BackfillRequest::new("echo", day, day).input(serde_json::json!({ "text": "day" }));
    let backfill: Done = rpc.call(methods::BackfillsStart { request }).await;
    eventually(pool, "SELECT count(*) = 3 FROM downbeat.run WHERE status = 'succeeded'", SOON).await;
    let failed: Uuid = sqlx::query_scalar(
        "UPDATE downbeat.run SET status = 'failed', failed_because = 'error' WHERE task_name = 'shout' RETURNING run_id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    let again = rpc.retry(failed).await.unwrap();
    assert_eq!(finished(pool, again, SOON).await.status, "succeeded");
    database.release().await;

    let id = backfill.id.expect("a backfill's id");
    eventually(pool, &format!("SELECT state <> 'running' FROM downbeat.backfill WHERE backfill_id = {id}"), SOON).await;
    assert_eq!(backfill_state(pool, id).await, ("done".to_owned(), Some("Every date has run.".to_owned())));
}
