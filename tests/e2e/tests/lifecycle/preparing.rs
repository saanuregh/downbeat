//! Preparing a run: bounded by its timeout, and fenced.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{input, local_rpc};
use support::{App, Database, SOON, eventually, finished};
use uuid::Uuid;

#[tokio::test]
async fn a_timeout_while_a_run_is_prepared_gets_another_attempt() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);
    let marker = std::env::temp_dir().join(format!("prepared-{}", Uuid::new_v4()));

    let run = client.start(times_out_while_prepared, Text { text: marker.display().to_string() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    let _ = std::fs::remove_file(&marker);
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.failures, 1, "the timeout counted as a failed attempt");
}

#[tokio::test]
async fn preparing_is_bounded_by_the_timeout_a_person_set() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    // Its condition takes five seconds, well within the task's own timeout.
    let request = input(json!({ "text": "in a hurry" })).timeout(Duration::from_secs(1));
    let started = rpc.start_task_with("slow_to_prepare", request).await;
    let done = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("timeout"), "{}", done.reason);
    assert!(done.reason.contains("preparing"), "{}", done.reason);
    assert_eq!(done.calls, 0, "the function was never called");
}

#[tokio::test]
async fn nothing_is_written_for_a_run_whose_fence_was_raised_while_it_was_prepared() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(slow_to_prepare, Text { text: "fenced".into() }).await.unwrap().run_id();
    let _app = App::start(&database);
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND status = 'running')"),
        SOON,
    )
    .await;

    // Marked, so a prepared write would show; the reaper leaves the run alone for 14 s.
    sqlx::query(
        "UPDATE downbeat.run SET fence = fence + 1, input_hash = 'untouched', turn_key = 'untouched' WHERE run_id = $1",
    )
    .bind(run)
    .execute(&database.pool)
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_secs(7)).await;

    let (input_hash, turn_key, calls): (Option<String>, Option<String>, i32) =
        sqlx::query_as("SELECT input_hash, turn_key, calls FROM downbeat.run WHERE run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(input_hash.as_deref(), Some("untouched"));
    assert_eq!(turn_key.as_deref(), Some("untouched"));
    assert_eq!(calls, 0, "the function was not started");
    let ended: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(ended, 0, "the run was not ended");
}
