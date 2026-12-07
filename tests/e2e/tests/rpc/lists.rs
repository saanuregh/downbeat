//! The RPC methods that no other test reaches: listing pauses, the runs list's typed filters, and
//! the audit list paged by `cursor`.

use crate::support;

use downbeat::rpc::Request;
use downbeat::rpc::types::{
    ActivePause, AuditEntry, Done, Page, PageRequest, PauseKind, PauseRequest, RunStatus, RunView, RunsQuery,
};
use downbeat_e2e::*;
use support::rpc::{LOCAL, Rpc, local_rpc, pause, resume};
use support::{Database, SOON, finished};

async fn pauses(rpc: &Rpc, limit: Option<u32>, cursor: Option<String>) -> Page<ActivePause> {
    rpc.call(Request::PausesList { page: PageRequest { limit, cursor } }).await
}

#[tokio::test]
async fn the_rpc_lists_pauses_by_kind_and_name() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    assert!(pauses(&rpc, None, None).await.items.is_empty());

    let request = PauseRequest::new("maintenance").until_resumed();
    let _: Done = rpc.call(pause(PauseKind::All, None, request.clone())).await;
    let _: Done = rpc.call(pause(PauseKind::Task, Some("echo"), request)).await;
    let first = pauses(&rpc, Some(1), None).await;
    assert_eq!((first.items[0].kind, first.items[0].name.as_str()), (PauseKind::All, "all"), "everything comes first");
    assert_eq!((first.items[0].pause.paused_by.as_str(), first.items[0].pause.note.as_str()), (LOCAL, "maintenance"));
    let cursor = first.next_cursor.expect("a second page");
    let second = pauses(&rpc, Some(1), Some(cursor)).await;
    assert_eq!((second.items[0].kind, second.items[0].name.as_str()), (PauseKind::Task, "echo"));

    let _: Done = rpc.call(resume(PauseKind::All, None)).await;
    let _: Done = rpc.call(resume(PauseKind::Task, Some("echo"))).await;
    assert!(pauses(&rpc, None, None).await.items.is_empty());
}

#[tokio::test]
async fn runs_filters_by_status_and_an_input_with_special_characters() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let tricky = rpc.start_task("echo", Text { text: "a&b c=d".into() }).await.run_id();
    let plain = rpc.start_task("echo", Text { text: "plain".into() }).await.run_id();
    finished(&database.pool, tricky, SOON).await;
    finished(&database.pool, plain, SOON).await;

    let runs = async |query: RunsQuery| -> Page<RunView> { rpc.call(Request::RunsList(query)).await };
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

    let first: Page<AuditEntry> = rpc.call(Request::AuditList { page: PageRequest::new().limit(1) }).await;
    let next = first.next_cursor.clone().expect("a second page");
    let by_cursor: Page<AuditEntry> =
        rpc.call(Request::AuditList { page: PageRequest { limit: Some(1), cursor: Some(next) } }).await;
    assert_ne!(by_cursor.items[0].audit_id, first.items[0].audit_id);
}
