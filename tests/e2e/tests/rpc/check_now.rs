//! What "check now" accepts.

use crate::support;

use downbeat::rpc::types::{Done, ErrorCode};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{local_rpc, refusal, start_later};
use support::{Database, SOON, eventually, finished, sql};
use uuid::Uuid;

#[tokio::test]
async fn check_now_calls_a_run_that_is_not_ready_again_at_once() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let file = std::env::temp_dir().join(format!("told-{}", Uuid::new_v4()));
    std::fs::write(&file, "go").unwrap();
    let run = rpc.start_job("not_ready_when_told", Text { text: file.display().to_string() }).await;
    let waiting = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND status = 'queued' AND queued_because = 'not_ready')",
        run.run_id()
    );
    eventually(&database.pool, &waiting, SOON).await;

    // Its `recheck_every` is a minute, so only "check now" calls it again this soon.
    let _: Done = rpc.call(Request::RunsCheckNow { id: run.run_id(), preview: false }).await;
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND calls >= 2)", run.run_id()),
        SOON,
    )
    .await;
    let _ = std::fs::remove_file(&file);
}

#[tokio::test]
async fn check_now_makes_a_run_waiting_on_a_need_due_and_refuses_any_other_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    database.hold("echo").await;

    let waiting = rpc.start_job("echo", Text { text: "needs".into() }).await.run_id();
    sql(
        &database,
        "UPDATE downbeat.run SET queued_because = 'need_not_met', run_at = now() + interval '1 hour' WHERE run_id = $1",
        waiting,
    )
    .await;
    let _: Done = rpc.call(Request::RunsCheckNow { id: waiting, preview: false }).await;
    let due: bool = sqlx::query_scalar("SELECT run_at <= now() FROM downbeat.run WHERE run_id = $1")
        .bind(waiting)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert!(due, "the run is due at once");

    let later = start_later(&rpc, "echo", json!({ "text": "later" })).await;
    let conflict = (Code::Conflict, Some(ErrorCode::Conflict));
    let refused = rpc.refused(Request::RunsCheckNow { id: later, preview: false }).await;
    assert_eq!(refusal(&refused), conflict, "a run scheduled later: {refused}");
    let preview = rpc.refused(Request::RunsCheckNow { id: later, preview: true }).await;
    assert_eq!(refusal(&preview), conflict, "its preview refuses it too: {preview}");

    let done = rpc.start_job("shout", Text { text: "done".into() }).await;
    finished(&database.pool, done.run_id(), SOON).await;
    let refused = rpc.refused(Request::RunsCheckNow { id: done.run_id(), preview: false }).await;
    assert_eq!(refusal(&refused), conflict, "a finished run: {refused}");
}
