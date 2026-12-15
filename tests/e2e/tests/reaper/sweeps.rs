//! The reaper ends what nothing else will: runs past their expiry or `start_within` (the default
//! one for a task this build does not have), and runs whose worker was lost with no attempt left; a
//! run it cannot end holds up no other.

use crate::support;

use std::time::Duration;

use downbeat::rpc::Request;
use downbeat::rpc::types::RunView;
use downbeat::{Event, InAppClient};
use downbeat_e2e::*;
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use support::rpc::{input, local_rpc, local_rpc_without_worker};
use support::{
    App, Backlog, Database, SOON, eventually, finished, queued_echo, queued_two_hours_ago, seed_backlog, sql,
    start_first_runs, worker_serving,
};
use uuid::Uuid;

#[tokio::test]
async fn a_queued_run_past_its_expiry_expires_even_after_a_start() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("echo").await;
    let _app = App::start(&database);

    let never_started = queued_echo(&client, "never started").await;
    let started_once = queued_echo(&client, "started once").await;
    sql(&database, "UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1", never_started)
        .await;
    sql(
        &database,
        "UPDATE downbeat.run SET expires_at = now() - interval '1 minute', calls = 1, queued_because = 'backing_off'
          WHERE run_id = $1",
        started_once,
    )
    .await;

    let done = finished(&database.pool, never_started, SOON).await;
    assert_eq!(done.status, "expired", "{}", done.reason);
    assert!(done.reason.contains("(it was paused)"), "the reason says the pause held it: {}", done.reason);
    let done = finished(&database.pool, started_once, SOON).await;
    assert_eq!(done.status, "expired", "a retry past the deadline is not started: {}", done.reason);
    assert!(done.reason.contains("waiting to try again"), "the reason says what it was waiting for: {}", done.reason);
}

#[tokio::test]
async fn a_run_queued_past_start_within_expires_with_its_last_reason_and_needs_attention() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let missing = Text { text: format!("/nonexistent/downbeat-{}", Uuid::new_v4()) };
    let run = rpc.start_task_with("waits_for_file", input(&missing)).await.run_id();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND queued_because = 'not_ready')"),
        SOON,
    )
    .await;
    // Held, so the sweep ends it rather than a worker's check before its next try.
    database.hold("waits_for_file").await;
    sql(
        &database,
        "UPDATE downbeat.run SET created_at = now() - interval '25 hours', due_at = now() - interval '25 hours'
          WHERE run_id = $1",
        run,
    )
    .await;

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("expired", None), "{}", done.reason);
    assert!(done.reason.contains("within 1d (start_within)"), "the reason names the setting: {}", done.reason);
    assert!(done.reason.contains("is not there yet"), "the reason ends with why it was waiting: {}", done.reason);
    let view: RunView = rpc.call(Request::RunsGet { id: run }).await;
    assert!(!view.expired_quietly);
    assert!(Event::Finished(view).needs_attention(), "a missed start alerts");
}

#[tokio::test]
async fn a_run_of_an_entry_that_expires_quietly_expires_past_start_within_with_no_attention() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;

    let later = downbeat::date!("2099-01-01");
    let run = rpc.start("starts_by_midnight_quietly", &()).for_date(later).send().await.unwrap().run_id();
    sql(
        &database,
        "UPDATE downbeat.run SET created_at = now() - interval '25 hours', due_at = now() - interval '25 hours'
          WHERE run_id = $1",
        run,
    )
    .await;

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "expired", "{}", done.reason);
    let view: RunView = rpc.call(Request::RunsGet { id: run }).await;
    assert!(view.expired_quietly, "its entry says .expire_quietly()");
    assert!(!Event::Finished(view).needs_attention());
}

// A run waits its full `start_within` from the later of when it was created and when it was due.
#[tokio::test]
async fn start_within_counts_from_the_later_of_when_a_run_was_created_and_when_it_was_due() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let later = Timestamp::now() + SignedDuration::from_hours(25);
    let booked_ahead =
        client.start(echo, Text { text: "the day after tomorrow".into() }).wait_until(later).await.unwrap().run_id();
    sql(&database, "UPDATE downbeat.run SET created_at = now() - interval '25 hours' WHERE run_id = $1", booked_ahead)
        .await;
    let made_late = queued_echo(&client, "due long before it was made").await;
    sql(&database, "UPDATE downbeat.run SET due_at = now() - interval '25 hours' WHERE run_id = $1", made_late).await;

    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());

    let (state, due_at): (String, jiff_sqlx::Timestamp) =
        sqlx::query_as("SELECT status, due_at FROM downbeat.run WHERE run_id = $1")
            .bind(booked_ahead)
            .fetch_optional(&database.pool)
            .await
            .unwrap()
            .expect("a run not yet due has not expired");
    assert_eq!(state, "queued");
    assert_eq!(due_at.to_jiff().as_microsecond(), later.as_microsecond(), "it is due when it may start");
    let waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = $1)")
        .bind(made_late)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(waiting, "a run made after its due time waits start_within from when it was made");
}

// 9.6: a queued run of a task this build does not have fails once it has waited the default
// `start_within` past its due time, not before.
#[tokio::test]
async fn a_run_of_a_task_this_build_does_not_have_fails_after_the_default_wait() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let recent = queued_echo(&client, "queued two hours ago").await;
    let old = queued_echo(&client, "queued over a day ago").await;
    sql(
        &database,
        "UPDATE downbeat.run SET task_name = 'retired_task', created_at = now() - interval '2 hours',
                due_at = now() - interval '2 hours' WHERE run_id = $1",
        recent,
    )
    .await;
    sql(
        &database,
        "UPDATE downbeat.run SET task_name = 'retired_task', created_at = now() - interval '25 hours',
                due_at = now() - interval '25 hours' WHERE run_id = $1",
        old,
    )
    .await;

    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());

    let done = finished(&database.pool, old, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("task_not_registered")));
    assert_eq!(done.reason, "Failed: gave up after 1d; this build does not have the task.");
    let waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = $1)")
        .bind(recent)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(waiting, "a run of an unknown task waits the default start_within");
}

/// As if worker `gone-1` had claimed the run and started its function an hour ago, then vanished.
async fn lost_an_hour_ago(database: &Database, run_id: Uuid) {
    sql(
        database,
        "UPDATE downbeat.run SET status = 'running', fence = fence + 1, lease_owner = 'gone-1', calls = 1,
                lease_expires_at = now() - interval '1 hour', function_started_at = now() - interval '1 hour'
          WHERE run_id = $1",
        run_id,
    )
    .await;
}

#[tokio::test]
async fn a_lost_worker_is_a_crash_retried_while_attempts_remain_and_failed_after() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let retried = client.start(counts, Seconds { seconds: 30 }).await.unwrap().run_id();
    let failed = queued_echo(&client, "one attempt only").await;
    lost_an_hour_ago(&database, retried).await;
    lost_an_hour_ago(&database, failed).await;

    // A server alone: the reaper runs, but no worker takes the run again.
    let _app = App::with(&database, &["server"], ScheduleGroup::Base);
    let backing_off = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{retried}' AND queued_because = 'backing_off')"
    );
    eventually(&database.pool, &backing_off, SOON).await;
    let (state, failures, calls, reason, last_call): (String, i16, i32, String, serde_json::Value) = sqlx::query_as(
        "SELECT status, failures, calls, queued_reason, call_log -> (jsonb_array_length(call_log) - 1)
           FROM downbeat.run WHERE run_id = $1",
    )
    .bind(retried)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!((state.as_str(), failures, calls), ("queued", 1, 1), "a failed attempt; the run keeps its turn");
    assert!(reason.starts_with("Attempt 1 of 3 failed (") && reason.contains("gone-1 was lost"), "{reason}");
    assert_eq!((&last_call["ended"], &last_call["worker"]), (&"worker_lost".into(), &"gone-1".into()), "{last_call}");

    let done = finished(&database.pool, failed, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("crash")), "{}", done.reason);
    assert!(done.reason.contains("gone-1 was lost"), "{}", done.reason);
    assert_eq!(done.failures, 1, "the lost call counts as a failed attempt");
    let reported: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.audit WHERE detail->>'event' = 'worker_lost' AND run_id = $1)",
    )
    .bind(failed)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(reported, "the loss is reported even when it ends the run");
}

// 3.7: only a running run can be asked to stop; the database refuses a queued one with a request.
#[tokio::test]
async fn a_queued_run_cannot_hold_a_cancel_request() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("echo").await;

    let run = queued_echo(&client, "unwanted").await;
    let refused = sqlx::query("UPDATE downbeat.run SET cancel_requested_by = 'asha' WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("run_cancel_only_while_running"), "{refused}");
}

#[tokio::test]
async fn a_run_whose_worker_died_before_its_function_started_is_queued_again_with_nothing_counted() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = queued_echo(&client, "claimed by a worker that died").await;
    // As if a worker had claimed it and died while preparing it.
    sql(
        &database,
        "UPDATE downbeat.run SET status = 'running', fence = fence + 1, lease_owner = 'gone-1',
                lease_expires_at = now() - interval '1 hour'
          WHERE run_id = $1",
        run,
    )
    .await;

    let _app = App::start(&database);
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!((done.failures, done.calls), (0, 1));
    let reported: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM downbeat.audit WHERE detail->>'event' = 'worker_lost' AND run_id = $1)",
    )
    .bind(run)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(!reported, "no worker_lost event for a function that never started");
}

#[tokio::test]
async fn a_worker_lost_after_the_function_started_is_reported() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let first = App::start(&database);

    let run = client.start(counts, Seconds { seconds: 3 }).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND function_started_at IS NOT NULL)"
        ),
        SOON,
    )
    .await;
    first.kill();
    sql(&database, "UPDATE downbeat.run SET lease_expires_at = now() - interval '1 hour' WHERE run_id = $1", run).await;

    let _second = App::start(&database);
    let reported = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.audit WHERE action = 'event'
          AND detail->>'event' = 'worker_lost' AND run_id = '{run}')"
    );
    eventually(&database.pool, &reported, SOON).await;
    let done = finished(&database.pool, run, Duration::from_secs(30)).await;
    assert_eq!((done.status.as_str(), done.failures), ("succeeded", 1), "{}", done.reason);
}

async fn state_of(pool: &PgPool, run: Uuid) -> (String, i16) {
    sqlx::query_as("SELECT status, failures FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

// 9.5: the reaper passes over a lost run whose row another transaction holds, and takes it back
// once the row is free.
#[tokio::test]
async fn the_reaper_skips_a_lost_run_whose_row_is_locked() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let first = App::start(&database);
    let mut runs = Vec::new();
    // Different inputs, so the second does not join the first.
    for seconds in [30, 31] {
        runs.push(client.start(counts, Seconds { seconds }).await.unwrap().run_id());
    }
    eventually(
        pool,
        "SELECT count(*) = 2 FROM downbeat.run WHERE task_name = 'counts' AND function_started_at IS NOT NULL",
        SOON,
    )
    .await;
    first.kill();
    sqlx::query("UPDATE downbeat.run SET lease_expires_at = now() - interval '1 hour' WHERE run_id = ANY($1)")
        .bind(&runs)
        .execute(pool)
        .await
        .unwrap();
    let (locked, free) = (runs[0], runs[1]);
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE run_id = $1 FOR UPDATE")
        .bind(locked)
        .execute(&mut *holder)
        .await
        .unwrap();

    // A server alone runs the reaper and claims nothing.
    let _reaper = App::with(&database, &["server"], ScheduleGroup::Base);
    let taken_back = format!("SELECT status = 'queued' FROM downbeat.run WHERE run_id = '{free}'");
    eventually(pool, &taken_back, SOON).await;
    // A sweep every five seconds: at least one more passes while the row is held.
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(state_of(pool, locked).await, ("running".to_owned(), 0), "the locked row was left alone");

    holder.commit().await.unwrap();
    let locked_back = format!("SELECT status = 'queued' FROM downbeat.run WHERE run_id = '{locked}'");
    eventually(pool, &locked_back, SOON).await;
    assert_eq!(state_of(pool, locked).await.1, 1);
}

// 9.5: a run the reaper cannot end holds up neither the other runs of its step nor the later steps.
#[tokio::test]
async fn a_run_that_cannot_be_ended_holds_up_no_other_sweep() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let stuck = client.start(echo, Text { text: "stuck".into() }).await.unwrap().run_id();
    let expired = client.start(echo, Text { text: "expired".into() }).await.unwrap().run_id();
    let waited_too_long = client.start(echo, Text { text: "waited too long".into() }).await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = ANY($1)")
        .bind([stuck, expired])
        .execute(pool)
        .await
        .unwrap();
    // Past the default `start_within` of a day: the step after expiry ends it.
    sqlx::query("UPDATE downbeat.run SET created_at = now() - interval '2 days', due_at = now() - interval '2 days' WHERE run_id = $1")
        .bind(waited_too_long)
        .execute(pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'this run cannot end, on purpose'; END $$",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE TRIGGER refuse BEFORE INSERT ON downbeat.run_history
         FOR EACH ROW WHEN (NEW.run_id = '{stuck}') EXECUTE FUNCTION refuse()"
    )))
    .execute(pool)
    .await
    .unwrap();

    // A server alone runs the reaper and claims nothing.
    let _reaper = App::with(&database, &["server"], ScheduleGroup::Base);
    assert_eq!(finished(pool, expired, SOON).await.status, "expired");
    assert_eq!(finished(pool, waited_too_long, SOON).await.status, "expired");
    let left: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = $1)")
        .bind(stuck)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(left, "the run that cannot end is still there");
}

// 9.6: runs that keep failing never fill every batch; the sweep walks past them to the rest.
#[tokio::test]
async fn more_failing_runs_than_a_batch_hold_up_no_later_run() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let mut stuck = Vec::new();
    for i in 0..150 {
        stuck.push(client.start(echo, Text { text: format!("stuck {i}") }).await.unwrap().run_id());
    }
    let good = client.start(echo, Text { text: "good".into() }).await.unwrap().run_id();
    sqlx::raw_sql(
        "CREATE TABLE stuck (run_id uuid PRIMARY KEY);
         CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF EXISTS (SELECT 1 FROM stuck WHERE run_id = NEW.run_id) THEN
             RAISE EXCEPTION 'this run cannot end, on purpose';
           END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER refuse BEFORE INSERT ON downbeat.run_history
         FOR EACH ROW EXECUTE FUNCTION refuse()",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO stuck SELECT unnest($1::uuid[])").bind(&stuck).execute(pool).await.unwrap();
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = ANY($1)")
        .bind(&stuck)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1")
        .bind(good)
        .execute(pool)
        .await
        .unwrap();

    // A server alone runs the reaper and claims nothing.
    let _reaper = App::with(&database, &["server"], ScheduleGroup::Base);
    assert_eq!(finished(pool, good, SOON).await.status, "expired");
}

/// Runs of a task at priority 0, queued two hours ago, put straight into the table.
async fn backlog_two_hours_old(database: &Database, task: &str, count: i64) {
    seed_backlog(database, Backlog::at_priority(task, count, 0)).await;
    queued_two_hours_ago(database, task).await;
}

/// Sequential scans of `downbeat.run` and the entries read from its indexes, counted so far,
/// with this connection's own counts sent first.
async fn reads_of_runs(connection: &PgPool) -> (i64, i64) {
    sqlx::query("SELECT pg_stat_force_next_flush()").execute(connection).await.unwrap();
    sqlx::query_as(
        "SELECT coalesce(t.seq_scan, 0),
                (SELECT coalesce(sum(i.idx_tup_read), 0)::int8 FROM pg_stat_user_indexes i WHERE i.relid = t.relid)
           FROM pg_stat_user_tables t WHERE t.schemaname = 'downbeat' AND t.relname = 'run'",
    )
    .fetch_one(connection)
    .await
    .unwrap()
}

// 9.5, 9.6, 16.1: with a large backlog and nothing to do, a sweep and a watch pass read none of it.
#[tokio::test]
async fn a_sweep_and_a_watch_pass_read_no_backlog_they_leave_alone() {
    // Every statement on one connection, so the statistics read count only the sweep's own reads.
    let pool =
        sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&Database::fresh().await.url).await.unwrap();
    let database = Database { url: String::new(), pool };
    backlog_two_hours_old(&database, "noop", 20_000).await;
    worker_serving(&database).await;
    start_first_runs(&database, 5).await;
    seed_backlog(&database, Backlog::at_priority("echo", 5, 0)).await;

    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    let before = reads_of_runs(&database.pool).await;
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    engine.watch(&database.pool).await.unwrap();
    let after = reads_of_runs(&database.pool).await;
    let (scans, entries) = (after.0 - before.0, after.1 - before.1);
    assert_eq!(scans, 0, "the sweep and the watch read the whole table {scans} times");
    assert!(entries < 200, "the sweep and the watch read {entries} index entries");
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE status = 'queued'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(queued, 20_000, "the sweep ended none of the backlog");
}

#[tokio::test]
async fn cancelling_a_prune_pass_releases_the_prune_advisory_lock() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    // Keep a dedicated pool alive across cancellation so a leaked advisory lock stays held if the
    // connection is returned to the pool instead of closed on drop.
    let prune_pool = sqlx::postgres::PgPoolOptions::new().max_connections(3).connect(&database.url).await.unwrap();

    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, until, paused_by, note)
         VALUES ('task', 'stuck-pause', now() - interval '1 minute', 'test', 'blocks prune')",
    )
    .execute(pool)
    .await
    .unwrap();
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.pause WHERE kind = 'task' AND name = 'stuck-pause' FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();

    let lock_held = "SELECT EXISTS (
        SELECT 1 FROM pg_locks
         WHERE locktype = 'advisory'
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";

    let task = {
        let prune_pool = prune_pool.clone();
        tokio::spawn(async move { downbeat::measure::prune_if_leader(&prune_pool, definition()).await })
    };
    eventually(pool, lock_held, SOON).await;

    // Cancel the prune task while it is holding the advisory lock, as shutdown `select!` does.
    task.abort();
    let _ = task.await;
    holder.rollback().await.unwrap();

    let lock_released = "SELECT NOT EXISTS (
        SELECT 1 FROM pg_locks
         WHERE locktype = 'advisory'
           AND database = (SELECT oid FROM pg_database WHERE datname = current_database()))";
    eventually(pool, lock_released, Duration::from_secs(3)).await;

    // Another pass can now acquire the lock and prune the expired pause row.
    downbeat::measure::prune_if_leader(pool, definition()).await.unwrap();
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.pause").fetch_one(pool).await.unwrap();
    assert_eq!(remaining, 0, "a subsequent prune pass acquired the lock and pruned");
    prune_pool.close().await;
}
