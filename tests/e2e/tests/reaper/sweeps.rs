//! The reaper ends what nothing else will: runs past their expiry or `start_within` (the default
//! one for a task this build does not have), and runs whose worker was lost with no attempt left; a
//! run it cannot end holds up no other.

use crate::support;

use std::time::Duration;

use downbeat::rpc::methods;
use downbeat::rpc::types::RunView;
use downbeat::{Event, InAppClient};
use downbeat_e2e::*;
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use support::rpc::{fresh_local_rpc, input, local_rpc_without_worker};
use support::{
    App, Backlog, Database, SOON, eventually, finished, lost_an_hour_ago, queued_echo, queued_two_hours_ago,
    seed_backlog, sql, start_first_runs, until_run, worker_serving,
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
async fn a_run_past_its_expiry_expires_with_its_last_reason_and_needs_attention() {
    let (database, rpc) = fresh_local_rpc().await;

    let missing = Text { text: format!("/nonexistent/downbeat-{}", Uuid::new_v4()) };
    let run = rpc.start_task_with("waits_for_file", input(&missing)).await.run_id();
    until_run(&database.pool, run, "queued_because = 'not_ready'").await;
    // Held, so the sweep ends it rather than a worker's check before its next try.
    database.hold("waits_for_file").await;
    sql(&database, "UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1", run).await;

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("expired", None), "{}", done.reason);
    assert!(done.reason.contains("is not there yet"), "the reason ends with why it was waiting: {}", done.reason);
    let view: RunView = rpc.call(methods::RunsGet { id: run }).await;
    assert!(!view.expired_quietly);
    assert!(Event::Finished(view).needs_attention(), "a missed start alerts");
}

#[tokio::test]
async fn a_run_of_an_entry_that_expires_quietly_expires_with_no_attention() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;

    let later = downbeat::date!("2099-01-01");
    let run = rpc.start("starts_by_midnight_quietly", &()).for_date(later).send().await.unwrap().run_id();
    sql(&database, "UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1", run).await;

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "expired", "{}", done.reason);
    let view: RunView = rpc.call(methods::RunsGet { id: run }).await;
    assert!(view.expired_quietly, "its entry says .expire_quietly()");
    assert!(!Event::Finished(view).needs_attention());
}

// A run waits its task's `start_within`, here the default day, from when it is due, whether or not
// this build has the task.
#[tokio::test]
async fn a_run_expires_start_within_after_it_is_due_even_when_its_task_is_gone() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let later = Timestamp::now() + SignedDuration::from_hours(25);
    let booked_ahead =
        client.start(echo, Text { text: "the day after tomorrow".into() }).wait_until(later).await.unwrap().run_id();
    let (due_at, expires_at): (jiff_sqlx::Timestamp, jiff_sqlx::Timestamp) =
        sqlx::query_as("SELECT due_at, expires_at FROM downbeat.run WHERE run_id = $1")
            .bind(booked_ahead)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(due_at.to_jiff().as_microsecond(), later.as_microsecond(), "it is due when it may start");
    assert_eq!(expires_at.to_jiff(), due_at.to_jiff() + SignedDuration::from_hours(24));

    // Due before it was created, it still has the whole of `start_within`.
    let made_late = client
        .start(echo, Text { text: "due yesterday".into() })
        .wait_until(Timestamp::now() - SignedDuration::from_hours(25))
        .await
        .unwrap()
        .run_id();
    let whole: bool = sqlx::query_scalar(
        "SELECT due_at < created_at AND expires_at = created_at + interval '1 day' FROM downbeat.run WHERE run_id = $1",
    )
    .bind(made_late)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(whole, "it counts from when it was created");

    let gone = queued_echo(&client, "its task is gone").await;
    sql(&database, "UPDATE downbeat.run SET task_name = 'retired_task' WHERE run_id = $1", gone).await;
    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    let status = async || -> String {
        sqlx::query_scalar("SELECT status FROM downbeat.run WHERE run_id = $1")
            .bind(gone)
            .fetch_one(&database.pool)
            .await
            .unwrap()
    };
    assert_eq!(status().await, "queued", "a newer build beside this one may have its task");
    sql(&database, "UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1", gone).await;
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    assert_eq!(
        status().await,
        "queued",
        "an unknown task is left for a newer build during the rolling-deploy grace window"
    );
    sql(&database, "UPDATE downbeat.run SET expires_at = now() - interval '20 minutes' WHERE run_id = $1", gone).await;
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    assert_eq!(status().await, "expired", "past the rolling-deploy grace window, a retired task expires");

    // Same rolling-deploy grace window applies to lost running runs of an unknown task.
    let gone_running = queued_echo(&client, "running retired task").await;
    sql(
        &database,
        "UPDATE downbeat.run SET task_name = 'retired_task', status = 'running', fence = fence + 1,
                lease_owner = 'gone-1', lease_expires_at = now() - interval '1 minute',
                function_started_at = now() - interval '2 minutes', started_at = now() - interval '2 minutes',
                calls = 1, queued_because = NULL
          WHERE run_id = $1",
        gone_running,
    )
    .await;
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    let running_status = async || -> String {
        sqlx::query_scalar("SELECT status FROM downbeat.run WHERE run_id = $1")
            .bind(gone_running)
            .fetch_one(&database.pool)
            .await
            .unwrap()
    };
    assert_eq!(running_status().await, "running", "unknown lost run waits for its newer build during grace");
    sql(
        &database,
        "UPDATE downbeat.run SET lease_expires_at = now() - interval '20 minutes' WHERE run_id = $1",
        gone_running,
    )
    .await;
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    assert_eq!(running_status().await, "failed", "past grace, a retired lost run is reaped");
}

#[tokio::test]
async fn a_lost_worker_is_a_crash_retried_while_attempts_remain_and_failed_after() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let retried = client.start(counts, Seconds { seconds: 30 }).await.unwrap().run_id();
    let failed = queued_echo(&client, "one attempt only").await;
    lost_an_hour_ago(&database, retried).await;
    lost_an_hour_ago(&database, failed).await;

    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    let because: Option<String> = sqlx::query_scalar("SELECT queued_because FROM downbeat.run WHERE run_id = $1")
        .bind(retried)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(because.as_deref(), Some("backing_off"));
    let (state, fence, failures, calls, reason, last_call): (String, i64, i32, i32, String, serde_json::Value) =
        sqlx::query_as(
            "SELECT status, fence, failures, calls, reason, call_log -> (jsonb_array_length(call_log) - 1)
           FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1",
        )
        .bind(retried)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!((state.as_str(), failures, calls), ("queued", 1, 1), "a failed attempt; the run keeps its turn");
    assert_eq!(fence, 2, "the claim raised the fence once and taking the run back raised it again");
    assert!(reason.starts_with("Attempt 1 of 3 failed (") && reason.contains("gone-1 was lost"), "{reason}");
    assert_eq!((&last_call["ended"], &last_call["worker"]), (&"worker_lost".into(), &"gone-1".into()), "{last_call}");

    let done = finished(&database.pool, failed, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("crash")), "{}", done.reason);
    assert!(done.reason.contains("gone-1 was lost"), "{}", done.reason);
    assert_eq!(done.failures, 1, "the lost call counts as a failed attempt");
    let reported: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.audit
          WHERE action = 'event' AND detail->>'event' = 'worker_lost' AND run_id = ANY($1)",
    )
    .bind([retried, failed])
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(reported, 2, "the loss is reported whether the run is tried again or ends");
}

#[tokio::test]
async fn a_lost_run_with_a_pending_cancel_ends_cancelled_with_nothing_counted() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = queued_echo(&client, "asked to stop, then lost").await;
    lost_an_hour_ago(&database, run).await;
    sql(&database, "UPDATE downbeat.run SET cancel_requested_by = 'asha' WHERE run_id = $1", run).await;

    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.reason.as_str()), ("cancelled", "Cancelled by asha."));
    assert_eq!((done.failures, done.failed_because), (0, None), "the lost call is not a failed attempt");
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
    // As if a worker had claimed an older queued run and died while preparing it.
    sql(
        &database,
        "UPDATE downbeat.run SET status = 'running', fence = fence + 1, lease_owner = 'gone-1',
                run_at = now() - interval '30 minutes', lease_expires_at = now() - interval '1 hour'
          WHERE run_id = $1",
        run,
    )
    .await;
    let original_run_at: jiff_sqlx::Timestamp = sqlx::query_scalar("SELECT run_at FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());
    let (status, after_run_at): (String, jiff_sqlx::Timestamp) =
        sqlx::query_as("SELECT status, run_at FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(status, "queued");
    assert_eq!(after_run_at.to_jiff(), original_run_at.to_jiff(), "unstarted take-back preserves FIFO run_at");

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

async fn state_of(pool: &PgPool, run: Uuid) -> (String, i32) {
    sqlx::query_as("SELECT status, failures FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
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
    let mut runs = Vec::new();
    // Different inputs, so the second does not join the first.
    for seconds in [30, 31] {
        let run = client.start(counts, Seconds { seconds }).await.unwrap().run_id();
        lost_an_hour_ago(&database, run).await;
        runs.push(run);
    }
    let (locked, free) = (runs[0], runs[1]);
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1 FOR UPDATE")
        .bind(locked)
        .execute(&mut *holder)
        .await
        .unwrap();

    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    assert_eq!(engine.sweep(pool).await, Vec::<String>::new());
    assert_eq!(state_of(pool, free).await.0, "queued", "the free row was taken back");
    assert_eq!(state_of(pool, locked).await, ("running".to_owned(), 0), "the locked row was left alone");

    holder.commit().await.unwrap();
    assert_eq!(engine.sweep(pool).await, Vec::<String>::new());
    assert_eq!(state_of(pool, locked).await, ("queued".to_owned(), 1), "taken back once the row is free");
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
         CREATE TRIGGER refuse BEFORE UPDATE ON downbeat.run
         FOR EACH ROW WHEN (NEW.finished_at IS NOT NULL) EXECUTE FUNCTION refuse()",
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

    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    let failed = engine.sweep(pool).await;
    assert_eq!(failed.len(), 150, "each run that cannot end is one error: {failed:?}");
    assert_eq!(finished(pool, good, SOON).await.status, "expired");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(left, 150, "the runs that cannot end are still there");
}

#[tokio::test]
async fn set_based_expiry_handles_multiple_batches_quiet_flags_and_deliveries() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let mut loud = Vec::with_capacity(120);
    for i in 0..120 {
        loud.push(client.start(echo, Text { text: format!("loud {i}") }).await.unwrap().run_id());
    }
    let quiet = client
        .start(dated_tasks::starts_by_midnight_quietly, ())
        .for_date(downbeat::date!("2099-01-02"))
        .await
        .unwrap()
        .run_id();
    // Put every run on the exact same expired timestamp so batch 2 must advance by `(expires_at, run_id)`.
    sqlx::query("UPDATE downbeat.run SET expires_at = now() - interval '1 minute'").execute(pool).await.unwrap();

    let engine = downbeat::measure::Engine::new(definition().on_event(|_| async {})).unwrap();
    let failed = engine.sweep(pool).await;
    assert!(failed.is_empty(), "{failed:?}");

    let (expired_loud, expired_quiet): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE status = 'expired' AND NOT expired_quietly),
                count(*) FILTER (WHERE status = 'expired' AND expired_quietly)
           FROM downbeat.run",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((expired_loud, expired_quiet), (120, 1));
    let queued_deliveries: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run_delivery").fetch_one(pool).await.unwrap();
    assert_eq!(queued_deliveries, 121, "every batch-expired run was queued for delivery");
    assert_eq!(finished(pool, quiet, SOON).await.status, "expired");
    assert_eq!(finished(pool, loud[119], SOON).await.status, "expired");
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
    let mut database = Database::fresh().await;
    database.pool = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&database.url).await.unwrap();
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

    // Another pass can now acquire the lock and prune the expired pause row, even on a single-connection pool.
    let one_conn = sqlx::postgres::PgPoolOptions::new().max_connections(1).connect(&database.url).await.unwrap();
    downbeat::measure::prune_if_leader(&one_conn, definition()).await.unwrap();
    one_conn.close().await;
    let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.pause").fetch_one(pool).await.unwrap();
    assert_eq!(remaining, 0, "a subsequent prune pass acquired the lock and pruned");
    prune_pool.close().await;
}

#[tokio::test]
async fn a_server_start_wakes_a_run_parked_for_a_next_scheduled_time_its_task_no_longer_waits_for() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = queued_echo(&client, "parked by an earlier build").await;
    // As a build whose `echo` waited for its next scheduled time left it: called once, then parked
    // until its expiry. This build's `echo` waits for a duration, so no scheduled time wakes it.
    sql(
        &database,
        "UPDATE downbeat.run SET calls = 1, queued_because = 'not_ready', run_at = expires_at WHERE run_id = $1",
        run,
    )
    .await;
    // Waits for a duration that reaches past its expiry: not parked, so not woken.
    let waiting = queued_echo(&client, "waits an hour past its expiry").await;
    sql(
        &database,
        "UPDATE downbeat.run SET calls = 1, queued_because = 'not_ready', run_at = expires_at + interval '1 hour'
          WHERE run_id = $1",
        waiting,
    )
    .await;
    // A parked run of a task this build does not know (new in a rolling deploy) is left parked.
    let unknown = queued_echo(&client, "parked by a newer build").await;
    sql(
        &database,
        "UPDATE downbeat.run SET task_name = 'future_build_task', calls = 1, queued_because = 'not_ready',
                run_at = expires_at
          WHERE run_id = $1",
        unknown,
    )
    .await;

    let _app = App::start(&database);
    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "the server start woke it: {}", done.reason);
    let still_waiting: bool =
        sqlx::query_scalar("SELECT run_at > expires_at FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
            .bind(waiting)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(still_waiting, "a wait for a duration is left alone");
    let unknown_still_parked: bool =
        sqlx::query_scalar("SELECT run_at = expires_at FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
            .bind(unknown)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(unknown_still_parked, "an older build leaves a newer build's parked task alone");
}

// Expiring runs inside a transaction with `FOR UPDATE OF r SKIP LOCKED`:
// 1. A row locked by a concurrent start (which moves its expiry ahead) is skipped and kept queued.
// 2. A concurrent start racing against a row already locked in the sweep batch waits for the batch
//    to expire the old row and creates a fresh queued run instead of losing the request.
#[tokio::test]
async fn a_start_that_joins_an_expired_run_during_a_sweep_keeps_it() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let same_work = || Text { text: "same work".into() };
    let ended_first = client.start(shout, Text { text: "ended first".into() }).await.unwrap().run_id();
    let joined = client.start(echo, same_work()).await.unwrap().run_id();
    for run in [ended_first, joined] {
        sql(&database, "UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1", run).await;
    }

    // Hold `joined` locked (as an in-flight start does), run a sweep, then extend its expiry:
    // `FOR UPDATE OF r SKIP LOCKED` skips `joined` while expiring `ended_first`.
    let mut holder = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE run_id = $1 FOR UPDATE")
        .bind(joined)
        .execute(&mut *holder)
        .await
        .unwrap();
    let engine = downbeat::measure::Engine::new(definition()).unwrap();
    let failed = engine.sweep(&database.pool).await;
    assert!(failed.is_empty(), "{failed:?}");
    holder.rollback().await.unwrap();

    let status = async |run: Uuid| {
        sqlx::query_scalar::<_, String>("SELECT status FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap()
    };
    assert_eq!(status(ended_first).await, "expired");
    assert_eq!(status(joined).await, "queued", "the locked expired row was skipped by SKIP LOCKED");
    assert_eq!(client.start(echo, same_work()).await.unwrap(), downbeat::Started::Joined(joined));
    assert!(engine.sweep(&database.pool).await.is_empty());
    assert_eq!(status(joined).await, "queued", "the start moved its expiry ahead");

    // Now race a concurrent start against an expired row already locked inside `expire_batch`:
    // the trigger holds `expire_batch` on `shout`, so `start(echo)` waits on `joined`'s lock until
    // the batch expires `joined`, then creates a fresh queued run instead of losing the request.
    let race_first = client.start(shout, Text { text: "race first".into() }).await.unwrap().run_id();
    for run in [race_first, joined] {
        sql(&database, "UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1", run).await;
    }
    sqlx::raw_sql(
        "CREATE FUNCTION public.slow() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_sleep(1); RETURN NEW; END $$;
         CREATE TRIGGER slow BEFORE UPDATE ON downbeat.run FOR EACH ROW
           WHEN (NEW.status = 'expired' AND NEW.task_name = 'shout') EXECUTE FUNCTION public.slow();",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let start = async {
        let sweeping = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE wait_event = 'PgSleep' AND datname = current_database())";
        eventually(&database.pool, sweeping, SOON).await;
        client.start(echo, same_work()).await.unwrap()
    };
    let (failed, started) = tokio::join!(engine.sweep(&database.pool), start);
    assert!(failed.is_empty(), "{failed:?}");
    let downbeat::Started::New(fresh) = started else {
        panic!("expected fresh run after locked row expired, got {started:?}");
    };
    assert_eq!(status(race_first).await, "expired");
    assert_eq!(status(joined).await, "expired");
    assert_eq!(status(fresh).await, "queued", "concurrent start created a fresh queued run");
}
