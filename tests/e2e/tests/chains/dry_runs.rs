//! Dry chains: a dry run creates only the children whose task takes `DryRun`, the chain view says
//! why the rest were left out, the previews list only what would be created, and a dry run of a
//! task without `DryRun` that reaches a worker ends as `bad_input`. `rehearsal_parent` is followed
//! by `rehearsed_child` (takes `DryRun`) and `not_rehearsed_child` (does not), and that one by
//! `below_not_rehearsed`.

use crate::support;

use downbeat::rpc::Request;
use downbeat::rpc::types::{ChainView, Done, MarkSucceededRequest, Preview};
use serde_json::json;
use sqlx::PgPool;
use support::rpc::{Rpc, local_rpc};
use support::{Database, Finished, SOON, finished, finished_task};
use uuid::Uuid;

const LEFT_OUT: &str = "Left out: this chain is a dry run, and not_rehearsed_child does not take `DryRun`.";

/// Starts `rehearsal_parent` as a dry run with this text and waits until it has finished.
async fn dry_parent(database: &Database, rpc: &Rpc, text: &str) -> Finished {
    let started = rpc.start("rehearsal_parent", &json!({ "text": text })).dry_run().send().await.unwrap();
    finished(&database.pool, started.run_id(), SOON).await
}

/// How many runs of `task`, finished or not, are in the chain.
async fn runs_in_chain(pool: &PgPool, task: &str, chain: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE task_name = $1 AND chain_id = $2)
              + (SELECT count(*) FROM downbeat.run_history WHERE task_name = $1 AND chain_id = $2)",
    )
    .bind(task)
    .bind(chain)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn is_dry(pool: &PgPool, run: Uuid) -> bool {
    sqlx::query_scalar("SELECT dry_run FROM downbeat.run_history WHERE run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_dry_run_leaves_out_a_child_without_dry_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let parent = dry_parent(&database, &rpc, "rehearsal").await;
    assert_eq!(parent.status, "succeeded", "{}", parent.reason);
    // The parent's ending creates its children in the same transaction, so none can come later.
    assert_eq!(runs_in_chain(&database.pool, "rehearsed_child", parent.chain_id).await, 1);
    assert_eq!(runs_in_chain(&database.pool, "not_rehearsed_child", parent.chain_id).await, 0);

    let real = rpc.start("rehearsal_parent", &json!({ "text": "real" })).send().await.unwrap().run_id();
    let real = finished(&database.pool, real, SOON).await;
    assert_eq!(runs_in_chain(&database.pool, "rehearsed_child", real.chain_id).await, 1);
    assert_eq!(runs_in_chain(&database.pool, "not_rehearsed_child", real.chain_id).await, 1, "a real chain has both");
}

#[tokio::test]
async fn a_dry_run_child_with_dry_run_is_created() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let parent = dry_parent(&database, &rpc, "rehearsal").await;
    let child = finished_task(&database.pool, "rehearsed_child", SOON).await;
    assert_eq!(child.chain_id, parent.chain_id);
    assert_eq!((child.status.as_str(), child.started_by.as_str()), ("succeeded", "link"), "{}", child.reason);
    assert!(is_dry(&database.pool, child.run_id).await, "the child is a dry run too");
}

#[tokio::test]
async fn the_chain_view_says_why_a_child_and_its_descendants_were_left_out() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let parent = dry_parent(&database, &rpc, "rehearsal").await;
    finished_task(&database.pool, "rehearsed_child", SOON).await;
    let chain: ChainView = rpc.call(Request::ChainsGet { id: parent.chain_id }).await;
    let reason = |task: &str| {
        let node = chain.nodes.iter().find(|node| node.task == task).unwrap_or_else(|| panic!("no node {task}"));
        node.reason.clone()
    };
    assert_eq!(reason("rehearsed_child"), None, "it ran");
    assert_eq!(reason("not_rehearsed_child").as_deref(), Some(LEFT_OUT));
    assert_eq!(reason("below_not_rehearsed").as_deref(), Some(LEFT_OUT), "it names the left-out child above it");
}

#[tokio::test]
async fn a_queued_dry_run_of_a_task_without_dry_run_ends_as_bad_input() {
    let database = Database::fresh().await;
    database.hold("not_rehearsed_child").await;
    let rpc = local_rpc(&database).await;

    // As a deploy whose task stopped taking `DryRun` finds its queued dry runs.
    let queued = rpc.start("not_rehearsed_child", &json!({ "text": "x" })).send().await.unwrap().run_id();
    sqlx::query("UPDATE downbeat.run SET dry_run = true WHERE run_id = $1")
        .bind(queued)
        .execute(&database.pool)
        .await
        .unwrap();
    database.release().await;

    let done = finished(&database.pool, queued, SOON).await;
    assert_eq!(
        (done.status.as_str(), done.failed_because.as_deref()),
        ("failed", Some("bad_input")),
        "{}",
        done.reason
    );
    assert_eq!(done.reason, "Failed: not_rehearsed_child does not take `DryRun`, so it cannot do a dry run.");
    assert_eq!(done.calls, 0, "its function was never called");

    // Retrying it would only fail the same way, so it is refused as starting one is.
    let refused = rpc.retry(queued).await.unwrap_err();
    assert!(refused.to_string().contains("does not support dry runs"), "{refused}");
}

#[tokio::test]
async fn the_start_preview_of_a_dry_run_lists_only_children_that_take_dry_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let start = || rpc.start("rehearsal_parent", &json!({ "text": "rehearsal" }));

    let dry = start().dry_run().preview().await.unwrap();
    assert!(dry.effects.contains(&"When it ends, it can start: rehearsed_child.".to_owned()), "{:?}", dry.effects);

    let real = start().preview().await.unwrap();
    assert!(
        real.effects.contains(&"When it ends, it can start: not_rehearsed_child, rehearsed_child.".to_owned()),
        "{:?}",
        real.effects
    );
}

#[tokio::test]
async fn marking_a_failed_dry_run_as_succeeded_creates_only_children_that_take_dry_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let parent = dry_parent(&database, &rpc, "fail, then be fixed").await;
    assert_eq!(parent.status, "failed", "{}", parent.reason);
    let mark = MarkSucceededRequest::new("fixed by hand").output(json!({ "text": "fixed" }));

    let preview: Preview =
        rpc.call(Request::RunsMarkSucceeded { id: parent.run_id, request: mark.clone(), preview: true }).await;
    let listed = preview.effects.iter().any(|effect| effect.ends_with("start what follows it: rehearsed_child."));
    assert!(listed, "{:?}", preview.effects);

    let _: Done = rpc.call(Request::RunsMarkSucceeded { id: parent.run_id, request: mark, preview: false }).await;
    let child = finished_task(&database.pool, "rehearsed_child", SOON).await;
    assert_eq!(child.chain_id, parent.chain_id);
    assert!(is_dry(&database.pool, child.run_id).await, "the child is a dry run too");
    assert_eq!(runs_in_chain(&database.pool, "not_rehearsed_child", parent.chain_id).await, 0);
}
