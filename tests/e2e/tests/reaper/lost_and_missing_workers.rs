//! The reaper's fence and call log for a lost worker (spec 9.5), and its `job_not_registered` sweep
//! with no worker row (9.6).

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use serde_json::Value;
use sqlx::PgPool;
use support::{App, Database, SOON, eventually, finished, queued_echo};
use uuid::Uuid;

async fn set(pool: &PgPool, sql: &'static str, run_id: Uuid) {
    sqlx::query(sql).bind(run_id).execute(pool).await.unwrap();
}

// 9.5: a lost worker's run goes back to the queue with its fence raised and a `worker_lost` call.
#[tokio::test]
async fn the_reaper_raises_the_fence_and_logs_a_worker_lost_call() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(counts, Seconds { seconds: 30 }).await.unwrap().run_id();
    // As if worker gone-1 had claimed it and started its function, then vanished.
    set(
        pool,
        "UPDATE downbeat.run SET status = 'running', fence = fence + 1, lease_owner = 'gone-1', calls = 1,
                lease_expires_at = now() - interval '1 hour', function_started_at = now() - interval '1 hour'
          WHERE run_id = $1",
        run,
    )
    .await;
    let fence: i64 =
        sqlx::query_scalar("SELECT fence FROM downbeat.run WHERE run_id = $1").bind(run).fetch_one(pool).await.unwrap();

    // A server alone: the reaper runs, but no worker takes the run again.
    let _app = App::with(&database, &["server"], "test");
    let lost = format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND failures = 1)");
    eventually(pool, &lost, SOON).await;

    let (state, after, last_call): (String, i64, Value) = sqlx::query_as(
        "SELECT status, fence, call_log -> (jsonb_array_length(call_log) - 1) FROM downbeat.run WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((state.as_str(), after), ("queued", fence + 1), "back to the queue, fence raised");
    assert_eq!(last_call["ended"], "worker_lost", "{last_call}");
    assert_eq!(last_call["worker"], "gone-1", "{last_call}");
}

// 9.6: with no row of a process in the worker role, old runs are not ended as job_not_registered.
#[tokio::test]
async fn no_job_not_registered_sweep_runs_while_no_worker_row_exists() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let old = queued_echo(&client, "from an older build").await;
    set(
        pool,
        "UPDATE downbeat.run SET job_name = 'retired_job', created_at = now() - interval '2 hours' WHERE run_id = $1",
        old,
    )
    .await;
    let unwanted = queued_echo(&client, "unwanted").await;
    set(pool, "UPDATE downbeat.run SET expires_at = now() - interval '1 minute' WHERE run_id = $1", unwanted).await;

    let _app = App::with(&database, &["server"], "test");
    // The expired run is ended by the same sweep, before it looks for unregistered jobs.
    assert_eq!(finished(pool, unwanted, SOON).await.status, "expired");
    tokio::time::sleep(Duration::from_secs(6)).await;

    let workers: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.worker").fetch_one(pool).await.unwrap();
    assert_eq!(workers, 0);
    let still_queued: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = $1)")
        .bind(old)
        .fetch_one(pool)
        .await
        .unwrap();
    assert!(still_queued, "two sweeps ran and left the run alone");
}
