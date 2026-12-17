//! What "check now" accepts.

use crate::support;

use downbeat::rpc::types::{Done, ErrorCode};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{local_rpc, refusal, start_later};
use support::{Database, SOON, finished, until_run};
use uuid::Uuid;

#[tokio::test]
async fn check_now_calls_a_run_that_is_not_ready_again_at_once() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let file = std::env::temp_dir().join(format!("told-{}", Uuid::new_v4()));
    std::fs::write(&file, "go").unwrap();
    let run = rpc.start_task("not_ready_when_told", Text { text: file.display().to_string() }).await;
    until_run(&database.pool, run.run_id(), "status = 'queued' AND queued_because = 'not_ready'").await;

    // Its `if_not_ready_wait` is a minute, so only "check now" calls it again this soon.
    let _: Done = rpc.call(Request::RunsCheckNow { id: run.run_id() }).await;
    until_run(&database.pool, run.run_id(), "calls >= 2").await;
    let _ = std::fs::remove_file(&file);
}

#[tokio::test]
async fn check_now_refuses_a_run_that_waits_on_no_check() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let later = start_later(&rpc, "echo", json!({ "text": "later" })).await;
    let conflict = (Code::Application, Some(ErrorCode::Conflict));
    let refused = rpc.refused(Request::RunsCheckNow { id: later }).await;
    assert_eq!(refusal(&refused), conflict, "a run scheduled later: {refused}");

    let done = rpc.start_task("shout", Text { text: "done".into() }).await;
    finished(&database.pool, done.run_id(), SOON).await;
    let refused = rpc.refused(Request::RunsCheckNow { id: done.run_id() }).await;
    assert_eq!(refusal(&refused), conflict, "a finished run: {refused}");
}
