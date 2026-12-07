//! The reaper's fence and call log for a lost worker (spec 9.5).

use crate::support;

use downbeat::InAppClient;
use downbeat_e2e::*;
use serde_json::Value;
use sqlx::PgPool;
use support::{App, Database, SOON, eventually};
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
    let _app = App::with(&database, &["server"], ScheduleGroup::Base);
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
