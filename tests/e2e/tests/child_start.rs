//! A child process must say it is ready within a minute; one that does not is given up on, and the
//! run waits in the queue with the reason.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use support::{App, Database, SOON, eventually, finished};

#[tokio::test]
async fn a_child_that_is_not_ready_within_a_minute_is_given_up_on() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with_env(
        &database,
        &["scheduler", "worker", "--queues", "default=1"],
        "test",
        &[("E2E_CHILD_STALLS", "1")],
    );

    let run = client.start(echo, Text { text: "never called".into() }).await.unwrap().run_id();
    let given_up = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND state = 'queued'
          AND queued_reason LIKE '%did not become ready within a minute%')"
    );
    // The slot's first child takes a minute to be given up on, and the run's own another.
    eventually(&database.pool, &given_up, Duration::from_secs(150)).await;
    let (starts, failures): (i32, i16) = sqlx::query_as("SELECT starts, failures FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!((starts, failures), (0, 0), "the function was never called, and nothing was counted");
}

/// The threads of a running process.
fn threads(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/task")).map_or(0, Iterator::count)
}

#[tokio::test]
async fn an_idle_spare_child_holds_one_thread_until_its_run() {
    let database = Database::fresh().await;
    let app = App::with(&database, &["worker", "--queues", "default=1"], "test");
    let spare = app.one_child_besides(&[]).await;
    // Ready once its runtime is up; a moment more for any thread it would start.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(threads(spare) <= 2, "an idle spare child has {} threads", threads(spare));
}

#[tokio::test]
async fn a_function_runs_on_a_multi_thread_runtime() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::with(&database, &["worker", "--queues", "default=1"], "test");
    let run = client.start(downbeat_e2e::process_rules::tells_its_runtime, ()).await.unwrap().run_id();
    let ended = finished(&database.pool, run, SOON).await;
    assert_eq!(ended.status, "succeeded", "{ended:?}");
    assert_eq!(ended.output, Some(serde_json::json!({ "text": "MultiThread" })));
}
