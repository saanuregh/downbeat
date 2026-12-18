//! The RPC methods that no other test reaches: listing pauses, the runs list's typed filters, and
//! the audit list paged by `cursor`.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{
    AuditEntry, ChainView, Done, Page, PageRequest, PauseKind, PauseRequest, RunStatus, RunView, RunsQuery,
};
use downbeat_e2e::*;
use support::rpc::{local_rpc, pause, resume};
use support::{Database, SOON, finished};

#[tokio::test]
async fn runs_filters_by_status_and_an_input_with_special_characters() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let tricky = rpc.start_task("echo", Text { text: "a&b c=d".into() }).await.run_id();
    let plain = rpc.start_task("echo", Text { text: "plain".into() }).await.run_id();
    finished(&database.pool, tricky, SOON).await;
    finished(&database.pool, plain, SOON).await;

    let runs = async |query: RunsQuery| -> Page<RunView> { rpc.call(methods::RunsList(query)).await };
    let query = RunsQuery::new().task("echo").status(RunStatus::Succeeded).input("text", "a&b c=d");
    let page = runs(query).await;
    let found: Vec<_> = page.items.iter().map(|run| run.run_id).collect();
    assert_eq!(found, [tricky]);

    let first = runs(RunsQuery::new().task("echo").limit(1)).await;
    let cursor = first.next_cursor.clone().expect("a second page");
    let second = runs(RunsQuery::new().task("echo").limit(1).cursor(cursor)).await;
    assert_ne!(first.items[0].run_id, second.items[0].run_id);
}

#[tokio::test]
async fn the_audit_list_pages_by_cursor() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let request = PauseRequest::new("for the audit").until_resumed();
    let _: Done = rpc.call(pause(PauseKind::All, None, request)).await;
    let _: Done = rpc.call(resume(PauseKind::All, None)).await;

    let first: Page<AuditEntry> = rpc.call(methods::AuditList { page: PageRequest::new().limit(1) }).await;
    let next = first.next_cursor.clone().expect("a second page");
    let by_cursor: Page<AuditEntry> =
        rpc.call(methods::AuditList { page: PageRequest { limit: Some(1), cursor: Some(next) } }).await;
    assert_ne!(by_cursor.items[0].audit_id, first.items[0].audit_id);
}

#[tokio::test]
async fn finished_runs_follow_a_page_that_unfinished_runs_fill_exactly() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let runs = async |query: RunsQuery| -> Page<RunView> { rpc.call(methods::RunsList(query)).await };
    database.hold("echo").await;
    let waiting = rpc.start_task("echo", Text { text: "waiting".into() }).await.run_id();
    let alone = runs(RunsQuery::new().task("echo").limit(1)).await;
    assert_eq!(alone.items.iter().map(|run| run.run_id).collect::<Vec<_>>(), [waiting]);
    assert_eq!(alone.next_cursor, None, "no finished run follows, so no page does");

    database.release().await;
    finished(&database.pool, waiting, SOON).await;
    let done = rpc.start_task("echo", Text { text: "done".into() }).await.run_id();
    finished(&database.pool, done, SOON).await;
    database.hold("echo").await;
    let queued = rpc.start_task("echo", Text { text: "queued".into() }).await.run_id();
    let first = runs(RunsQuery::new().task("echo").limit(1)).await;
    assert_eq!(first.items.iter().map(|run| run.run_id).collect::<Vec<_>>(), [queued]);
    let cursor = first.next_cursor.expect("the finished runs are on a later page");
    let second = runs(RunsQuery::new().task("echo").limit(1).cursor(cursor)).await;
    assert_eq!(second.items.iter().map(|run| run.run_id).collect::<Vec<_>>(), [done]);
    let cursor = second.next_cursor.expect("one more finished run");
    let third = runs(RunsQuery::new().task("echo").limit(1).cursor(cursor)).await;
    assert_eq!(third.items.iter().map(|run| run.run_id).collect::<Vec<_>>(), [waiting]);
    assert_eq!(third.next_cursor, None);
}

#[tokio::test]
async fn a_chain_shows_the_newest_twenty_runs_of_each_task() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let minutes_ago: Vec<i64> = (1..=25).rev().collect();
    let chain = support::finished_chain(&database.pool, "basics", "echo", &minutes_ago, false).await;
    let view: ChainView = rpc.call(methods::ChainsGet { id: chain }).await;
    let node = view.nodes.iter().find(|node| node.task == "echo").expect("echo's node");
    assert_eq!(node.runs.len(), 20, "{:?}", node.runs);
    assert!(node.runs.windows(2).all(|pair| pair[0].at >= pair[1].at), "newest first");
    assert!(view.nodes.iter().filter(|node| node.task != "echo").all(|node| node.runs.is_empty()));
}
