//! The reaper ends what nothing else will: runs past their expiry or `give_up_after`, runs of a job
//! no worker has, and runs whose worker was lost with no attempt left. A worker cut off from its database stops.
//! It also deletes expired used-token records. Callbacks older than a day are dropped.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use support::{App, Database, SOON, eventually, finished};
use uuid::Uuid;

async fn queued_echo(client: &InAppClient, text: &str) -> Uuid {
    client.start(echo, Text { text: text.into() }).await.unwrap().run_id()
}

async fn set(database: &Database, sql: &'static str, run_id: Uuid) {
    sqlx::query(sql).bind(run_id).execute(&database.pool).await.unwrap();
}

#[tokio::test]
async fn a_queued_run_past_its_expiry_expires_even_after_a_start() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("echo").await;
    let _app = App::start(&database);

    let never_started = queued_echo(&client, "never started").await;
    let started_once = queued_echo(&client, "started once").await;
    set(&database, "UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1", never_started)
        .await;
    set(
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
async fn a_run_queued_past_give_up_after_fails_with_its_last_reason() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let missing = Text { text: format!("/nonexistent/downbeat-{}", Uuid::new_v4()) };
    let run = client.start(waits_for_file, missing).await.unwrap().run_id();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND queued_because = 'not_ready')"),
        SOON,
    )
    .await;
    set(
        &database,
        "UPDATE downbeat.run SET created_at = now() - interval '25 hours', due_at = now() - interval '25 hours'
          WHERE run_id = $1",
        run,
    )
    .await;

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("gave_up")));
    assert!(done.reason.contains("is not there yet"), "the reason ends with why it was waiting: {}", done.reason);
}

#[tokio::test]
async fn a_start_due_later_than_give_up_after_waits_until_due() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let later = chrono::Utc::now() + chrono::TimeDelta::hours(25);
    let run =
        client.start(echo, Text { text: "the day after tomorrow".into() }).not_before(later).await.unwrap().run_id();
    set(&database, "UPDATE downbeat.run SET created_at = now() - interval '25 hours' WHERE run_id = $1", run).await;

    let engine = downbeat::measure::Engine::new(definition(), Some("test")).unwrap();
    assert_eq!(engine.sweep(&database.pool).await, Vec::<String>::new());

    let (state, due_at): (String, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as("SELECT state, due_at FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_optional(&database.pool)
            .await
            .unwrap()
            .expect("a run not yet due is not given up");
    assert_eq!(state, "queued");
    assert_eq!(due_at.timestamp_micros(), later.timestamp_micros(), "it is due when it may start");
}

#[tokio::test]
async fn a_run_of_a_job_no_worker_has_ends_after_an_hour() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("echo").await;
    let _app = App::start(&database);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;

    let run = queued_echo(&client, "from an older build").await;
    set(
        &database,
        "UPDATE downbeat.run SET job_name = 'retired_job', created_at = now() - interval '2 hours' WHERE run_id = $1",
        run,
    )
    .await;

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failed_because.as_deref()), ("failed", Some("job_not_registered")));
}

/// As if worker `gone-1` had claimed the run and started its function an hour ago, then vanished.
async fn lost_an_hour_ago(database: &Database, run_id: Uuid) {
    set(
        database,
        "UPDATE downbeat.run SET state = 'running', fence = fence + 1, lease_owner = 'gone-1', calls = 1,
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

    // A scheduler alone: the reaper runs, but no worker takes the run again.
    let _app = App::with(&database, &["scheduler"], "test");
    let backing_off = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{retried}' AND queued_because = 'backing_off')"
    );
    eventually(&database.pool, &backing_off, SOON).await;
    let (state, failures, calls, reason, last_call): (String, i16, i32, String, serde_json::Value) = sqlx::query_as(
        "SELECT state, failures, calls, queued_reason, call_log -> (jsonb_array_length(call_log) - 1)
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

#[tokio::test]
async fn a_worker_cut_off_from_its_database_stops_the_run_and_says_so_later() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(counts, Seconds { seconds: 30 }).await.unwrap().run_id();
    let checkpointed =
        format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND checkpoint IS NOT NULL)");
    eventually(&database.pool, &checkpointed, SOON).await;

    // Holding the run's row blocks every heartbeat, as a lost database would.
    let mut blocker = database.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM downbeat.run WHERE run_id = $1 FOR UPDATE")
        .bind(run)
        .execute(&mut *blocker)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    blocker.commit().await.unwrap();

    let reported = "SELECT EXISTS (SELECT 1 FROM downbeat.audit
                     WHERE action = 'event' AND detail->>'event' = 'database_unreachable')";
    eventually(&database.pool, reported, Duration::from_secs(30)).await;
    let ended: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run_history WHERE run_id = $1)")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(!ended, "the cut-off worker recorded nothing for the run");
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
async fn events_reach_on_event_and_one_that_does_not_decode_is_skipped() {
    let database = Database::fresh().await;
    let app = App::start(&database);
    let insert = |detail: serde_json::Value| {
        let pool = database.pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "WITH a AS (INSERT INTO downbeat.audit (actor, action, detail)
                 VALUES ('engine', 'event', $1) RETURNING audit_id),
                 d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
                 SELECT audit_id FROM a",
            )
            .bind(detail)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let known = insert(serde_json::json!({ "event": "database_unreachable", "worker": "w-1" })).await;
    let unknown = insert(serde_json::json!({ "event": "something_from_a_newer_build" })).await;

    let delivered =
        |id: i64| format!("SELECT NOT EXISTS (SELECT 1 FROM downbeat.event_delivery WHERE audit_id = {id})");
    eventually(&database.pool, &delivered(known), SOON).await;
    eventually(&database.pool, &delivered(unknown), SOON).await;
    assert_eq!(
        std::fs::read_to_string(app.finished_dir.join(format!("event-{known}"))).unwrap(),
        "database_unreachable"
    );
    assert!(
        !app.finished_dir.join(format!("event-{unknown}")).exists(),
        "an event this build does not know is skipped"
    );
}

#[tokio::test]
async fn a_run_whose_worker_died_before_its_function_started_is_queued_again_with_nothing_counted() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = queued_echo(&client, "claimed by a worker that died").await;
    // As if a worker had claimed it and died while preparing it.
    set(
        &database,
        "UPDATE downbeat.run SET state = 'running', fence = fence + 1, lease_owner = 'gone-1',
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
    set(&database, "UPDATE downbeat.run SET lease_expires_at = now() - interval '1 hour' WHERE run_id = $1", run).await;

    let _second = App::start(&database);
    let reported = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.audit WHERE action = 'event'
          AND detail->>'event' = 'worker_lost' AND run_id = '{run}')"
    );
    eventually(&database.pool, &reported, SOON).await;
    let done = finished(&database.pool, run, Duration::from_secs(30)).await;
    assert_eq!((done.status.as_str(), done.failures), ("succeeded", 1), "{}", done.reason);
}

#[tokio::test]
async fn the_reaper_deletes_expired_used_token_records() {
    let database = Database::fresh().await;
    sqlx::query(
        "INSERT INTO downbeat.used_token (caller, jti, expires_at)
         VALUES ('billing', 'expired', now() - interval '1 minute'), ('billing', 'current', now() + interval '1 hour')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let _app = App::start(&database);

    eventually(&database.pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.used_token WHERE jti = 'expired')", SOON)
        .await;
    let kept: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.used_token WHERE jti = 'current')")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(kept, "a record that has not expired stays");
}

#[tokio::test]
async fn a_finished_run_delivery_for_a_run_that_finished_over_a_day_ago_is_dropped() {
    let database = Database::fresh().await;
    let chain = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_job) VALUES ($1, 'basics', 'echo')")
        .bind(chain)
        .execute(&database.pool)
        .await
        .unwrap();
    let (stale, recent) = (Uuid::new_v4(), Uuid::new_v4());
    for (run, finished_ago) in [(stale, "25 hours"), (recent, "1 minute")] {
        sqlx::query(
            "WITH h AS (INSERT INTO downbeat.run_history (run_id, job_name, queue, priority, due_at, started_by, chain_id,
                    created_at, status, reason, finished_at)
             VALUES ($1, 'echo', 'default', 0, now(), 'person', $2, now() - $3::interval, 'succeeded', 'Succeeded.',
                     now() - $3::interval) RETURNING run_id)
             INSERT INTO downbeat.run_delivery (run_id) SELECT run_id FROM h",
        )
        .bind(run)
        .bind(chain)
        .bind(finished_ago)
        .execute(&database.pool)
        .await
        .unwrap();
    }
    let app = App::start(&database);

    for run in [stale, recent] {
        let delivered = format!("SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = '{run}')");
        eventually(&database.pool, &delivered, SOON).await;
    }
    assert!(app.finished_dir.join(recent.to_string()).exists(), "a recent run is delivered");
    assert!(!app.finished_dir.join(stale.to_string()).exists(), "a run that finished over a day ago is dropped");
}
