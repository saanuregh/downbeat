//! The RPC methods that no other test reaches: listing pauses, previewing an action, the runs
//! list's typed filters, and the audit list paged by `cursor`.

use crate::support;

use chrono::NaiveDate;
use downbeat::rpc::Request;
use downbeat::rpc::types::{
    ActivePause, AuditEntry, BackfillRequest, BackfillView, Done, Page, PauseKind, PauseRequest, Preview, RunStatus,
    RunView, RunsQuery,
};
use downbeat_e2e::*;
use support::rpc::{LOCAL, Rpc, local_rpc, pause, resume};
use support::{Database, SOON, finished};

async fn pauses(rpc: &Rpc, limit: Option<i64>, cursor: Option<String>) -> Page<ActivePause> {
    rpc.call(Request::PausesList { limit, cursor }).await
}

#[tokio::test]
async fn the_rpc_lists_pauses_by_kind_and_name() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    assert!(pauses(&rpc, None, None).await.items.is_empty());

    let request = PauseRequest::new("maintenance").until_resumed();
    let _: Done = rpc.call(pause(PauseKind::All, None, request.clone())).await;
    let _: Done = rpc.call(pause(PauseKind::Job, Some("echo"), request)).await;
    let first = pauses(&rpc, Some(1), None).await;
    assert_eq!((first.items[0].kind, first.items[0].name.as_str()), (PauseKind::All, "all"), "everything comes first");
    assert_eq!((first.items[0].pause.paused_by.as_str(), first.items[0].pause.note.as_str()), (LOCAL, "maintenance"));
    let cursor = first.next_cursor.expect("a second page");
    let second = pauses(&rpc, Some(1), Some(cursor)).await;
    assert_eq!((second.items[0].kind, second.items[0].name.as_str()), (PauseKind::Job, "echo"));

    let _: Done = rpc.call(resume(PauseKind::All, None)).await;
    let _: Done = rpc.call(resume(PauseKind::Job, Some("echo"))).await;
    assert!(pauses(&rpc, None, None).await.items.is_empty());
}

#[tokio::test]
async fn previewing_a_pause_and_a_backfill_changes_nothing() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let request = PauseRequest::new("maintenance").until_resumed();
    let paused: Preview =
        rpc.call(Request::PausesAdd { kind: PauseKind::Job, name: Some("echo".into()), request, preview: true }).await;
    assert!(!paused.effects.is_empty(), "{paused:?}");
    let day = NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
    let backfill: Preview =
        rpc.call(Request::BackfillsStart { request: BackfillRequest::new("dated", day, day), preview: true }).await;
    assert!(!backfill.effects.is_empty(), "{backfill:?}");

    assert!(pauses(&rpc, None, None).await.items.is_empty());
    let backfills: Page<BackfillView> = rpc.call(Request::BackfillsList { job: None, limit: None, cursor: None }).await;
    assert!(backfills.items.is_empty());
    let audit: Page<AuditEntry> = rpc.call(Request::AuditList { limit: None, cursor: None }).await;
    assert!(audit.items.is_empty());
}

#[tokio::test]
async fn runs_filters_by_status_and_an_input_with_special_characters() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let tricky = rpc.start_job("echo", Text { text: "a&b c=d".into() }).await.run_id();
    let plain = rpc.start_job("echo", Text { text: "plain".into() }).await.run_id();
    finished(&database.pool, tricky, SOON).await;
    finished(&database.pool, plain, SOON).await;

    let runs = async |query: RunsQuery| -> Page<RunView> { rpc.call(Request::RunsList(query)).await };
    let query = RunsQuery::new().job("echo").status(RunStatus::Succeeded).input("text", "a&b c=d");
    let page = runs(query).await;
    let found: Vec<_> = page.items.iter().map(|run| run.run_id).collect();
    assert_eq!(found, [tricky]);

    let first = runs(RunsQuery::new().job("echo").limit(1)).await;
    let cursor = first.next_cursor.clone().expect("a second page");
    let second = runs(RunsQuery::new().job("echo").limit(1).cursor(cursor)).await;
    assert_ne!(first.items[0].run_id, second.items[0].run_id);
}

#[tokio::test]
async fn the_audit_list_pages_by_cursor() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let request = PauseRequest::new("for the audit").until_resumed();
    let _: Done = rpc.call(pause(PauseKind::All, None, request)).await;
    let _: Done = rpc.call(resume(PauseKind::All, None)).await;

    let first: Page<AuditEntry> = rpc.call(Request::AuditList { limit: Some(1), cursor: None }).await;
    let next = first.next_cursor.clone().expect("a second page");
    let by_cursor: Page<AuditEntry> = rpc.call(Request::AuditList { limit: Some(1), cursor: Some(next) }).await;
    assert_ne!(by_cursor.items[0].audit_id, first.items[0].audit_id);
}
