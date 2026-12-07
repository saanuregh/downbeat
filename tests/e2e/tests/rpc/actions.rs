//! The RPC's actions, through `downbeat::rpc::Client`: each does what its preview says.

use crate::support;

use std::time::Duration;

use chrono::NaiveDate;
use downbeat::rpc::types::{
    BackfillRequest, ChainView, Done, ErrorCode, FailedBecause, MarkSucceededRequest, Page, PauseKind, PauseRequest,
    PipelineView, QueuedBecause, RunStatus, RunView, RunsQuery, Started, TaskView,
};
use downbeat::rpc::{Code, Error, Request};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{LOCAL, input, keyed_rpc, local_rpc, pause, refusal, resume};
use support::{Database, SOON, eventually, finished};

/// The sentence of a refused call.
fn message(error: &Error) -> &str {
    match error {
        Error::Refused { message, .. } => message,
        other => panic!("not a JSON-RPC error: {other}"),
    }
}

#[tokio::test]
async fn runs_are_listed_with_their_reasons() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let started = rpc.start_task("panics", ()).await;
    finished(&database.pool, started.run_id(), SOON).await;

    let failed: Page<RunView> = rpc.call(Request::RunsList(RunsQuery::new().status(RunStatus::Failed))).await;
    assert_eq!(failed.items.len(), 1);
    assert_eq!(failed.items[0].failed_because, Some(FailedBecause::Panic));

    let run = rpc.run(started.run_id()).await;
    assert!(run.reason.starts_with("Failed: the function panicked"), "{}", run.reason);
    assert_eq!(run.detail.unwrap().call_log.len(), 1);
}

#[tokio::test]
async fn a_running_task_can_be_cancelled() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let started = rpc.start_task("counts", Seconds { seconds: 30 }).await;
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND calls > 0)", started.run_id()),
        SOON,
    )
    .await;
    let _: Done = rpc.call(Request::RunsCancel { id: started.run_id(), preview: false }).await;
    let done = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(done.status, "cancelled");
    assert_eq!(done.reason, format!("Cancelled by {LOCAL}."));
}

#[tokio::test]
async fn a_paused_task_holds_its_runs_until_resumed() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let until = chrono::Utc::now() + chrono::TimeDelta::hours(1);
    let _: Done =
        rpc.call(pause(PauseKind::Task, Some("echo"), PauseRequest::new("bad upstream data").until(until))).await;

    let started = rpc.start_task("echo", Text { text: "held".into() }).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let held = rpc.run(started.run_id()).await;
    assert_eq!(held.queued_because, Some(QueuedBecause::Paused));
    assert!(held.reason.contains("bad upstream data"), "{}", held.reason);

    let _: Done = rpc.call(resume(PauseKind::Task, Some("echo"))).await;
    assert_eq!(finished(&database.pool, started.run_id(), SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_pause_needs_an_end_or_an_explicit_until_resumed() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let refused = rpc.refused(pause(PauseKind::Task, Some("echo"), PauseRequest::new("why"))).await;
    assert_eq!(refusal(&refused), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{refused}");
}

#[tokio::test]
async fn a_failed_step_can_be_retried_in_its_chain_or_marked_as_succeeded() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let failed = rpc.start_task("panics", ()).await;
    let failed_run = finished(&database.pool, failed.run_id(), SOON).await;
    let retried: Done = rpc.call(Request::RunsRetry { id: failed.run_id(), preview: false }).await;
    let retry = finished(&database.pool, retried.run_id.expect("a retry names its run"), SOON).await;
    assert_eq!(retry.chain_id, failed_run.chain_id);

    let note = MarkSucceededRequest::new("fixed by hand");
    let _: Done = rpc.call(Request::RunsMarkSucceeded { id: failed.run_id(), request: note, preview: false }).await;
    let marked = rpc.run(failed.run_id()).await;
    assert_eq!(marked.status, RunStatus::Succeeded);
    assert_eq!(marked.marked_by.as_deref(), Some(LOCAL));
}

#[tokio::test]
async fn a_backfill_needs_a_dated_task() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let day = NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();

    assert!(rpc.task("dated").await.dated);
    assert!(!rpc.task("report").await.dated);

    let backfill = |request| Request::BackfillsStart { request, preview: false };
    let unnamed = rpc.refused(backfill(BackfillRequest::new("report", day, day))).await;
    assert_eq!(refusal(&unnamed), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{unnamed}");
    assert!(message(&unnamed).starts_with("report is not dated"), "{unnamed}");
    let named = rpc.refused(backfill(BackfillRequest::new("dated", day, day).schedule("report"))).await;
    assert_eq!(refusal(&named), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "{named}");
    assert_eq!(message(&named), "report is not one of dated's schedules");
    let _: Done = rpc.call(backfill(BackfillRequest::new("dated", day, day))).await;
}

#[tokio::test]
async fn a_backfill_runs_each_weekday_in_the_range_in_order() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    // 2030-01-04 is a Friday; the 5th and 6th are a weekend, which are not dates of the task.
    let request = BackfillRequest::new(
        "dated",
        NaiveDate::from_ymd_opt(2030, 1, 4).unwrap(),
        NaiveDate::from_ymd_opt(2030, 1, 7).unwrap(),
    );
    let _: Done = rpc.call(Request::BackfillsStart { request, preview: false }).await;
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.backfill WHERE state = 'done')",
        Duration::from_secs(30),
    )
    .await;
    let days: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT output FROM downbeat.run_history WHERE task_name = 'dated' ORDER BY finished_at")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(days, [json!("2030-01-04"), json!("2030-01-07")]);
}

#[tokio::test]
async fn a_chain_shows_every_task_it_could_reach() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let started = rpc.start_task("echo", Text { text: "chain".into() }).await;
    let first = finished(&database.pool, started.run_id(), SOON).await;
    support::finished_task(&database.pool, "both", SOON).await;
    let chain: ChainView = rpc.call(Request::ChainsGet { id: first.chain_id }).await;
    let tasks: Vec<&str> = chain.nodes.iter().map(|node| node.task.as_str()).collect();
    assert_eq!(tasks[0], "echo");
    for task in ["shout", "both", "after_change"] {
        assert!(tasks.contains(&task), "{tasks:?}");
    }
}

#[tokio::test]
async fn a_task_names_the_tasks_it_follows_in_the_order_written() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    assert_eq!(rpc.task("both").await.parents, ["echo", "shout"]);
    assert!(rpc.task("echo").await.parents.is_empty(), "echo follows no task");
    let tasks: Vec<TaskView> = rpc.call(Request::TasksList {}).await;
    let listed = tasks.iter().find(|task| task.name == "shout").unwrap();
    assert_eq!(listed.parents, ["echo"], "the list shows them too");
}

#[tokio::test]
async fn a_caller_sees_every_chain_and_step_of_a_pipeline() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let product = downbeat::InAppClient::connect(definition, &database.url).await.unwrap();
    let other = product.start(guarded, Number { n: 1 }).await.unwrap();
    finished(&database.pool, other.run_id(), SOON).await;
    let own = rpc.start_task("echo", Text { text: "mine".into() }).await;
    finished(&database.pool, own.run_id(), SOON).await;
    support::finished_task(&database.pool, "both", SOON).await;

    let basics: PipelineView = rpc.call(Request::PipelinesGet { name: "basics".into() }).await;
    let mut firsts: Vec<&str> = basics.recent_chains.iter().map(|chain| chain.first_task.as_str()).collect();
    firsts.sort_unstable();
    assert_eq!(firsts, ["echo", "guarded"]);
    let echo_chain = basics.recent_chains.iter().find(|chain| chain.first_task == "echo").unwrap();
    for step in ["echo", "shout", "both"] {
        assert!(echo_chain.statuses.contains_key(step), "{step}: {:?}", echo_chain.statuses);
    }

    let listed: Vec<PipelineView> = rpc.call(Request::PipelinesList {}).await;
    let mut firsts: Vec<&str> =
        listed.iter().flat_map(|pipeline| &pipeline.recent_chains).map(|chain| chain.first_task.as_str()).collect();
    firsts.sort_unstable();
    assert_eq!(firsts, ["echo", "guarded"], "the list of pipelines shows the same chains");
}

#[tokio::test]
async fn concurrent_retries_with_one_idempotency_key_create_one_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let attempts = (0..8).map(|_| {
        rpc.client.call_as::<Started>(Request::TasksStart {
            name: "echo".into(),
            request: input(Text { text: "once".into() }).even_if_queued(),
            idempotency_key: Some("payment-9".into()),
            preview: false,
        })
    });
    let results = futures::future::join_all(attempts).await;
    let ids: std::collections::BTreeSet<_> = results.into_iter().map(|result| result.unwrap().run_id()).collect();
    assert_eq!(ids.len(), 1, "{ids:?}");
}

#[tokio::test]
async fn pausing_everything_holds_every_task_until_resumed() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let _: Done =
        rpc.call(pause(PauseKind::All, None, PauseRequest::new("database maintenance").until_resumed())).await;

    let started = rpc.start_task("echo", Text { text: "held".into() }).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let held = rpc.run(started.run_id()).await;
    assert_eq!(held.queued_because, Some(QueuedBecause::Paused));
    assert!(held.reason.contains("database maintenance"), "{}", held.reason);

    let _: Done = rpc.call(resume(PauseKind::All, None)).await;
    assert_eq!(finished(&database.pool, started.run_id(), SOON).await.status, "succeeded");
}
