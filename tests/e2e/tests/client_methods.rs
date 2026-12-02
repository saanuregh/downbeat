//! The client's methods that no other test reaches: listing pauses, previewing an action, the runs
//! list's typed filters, and the audit list paged by `cursor` as well as `before`.

use crate::support;

use chrono::NaiveDate;
use downbeat_client::PauseTarget;
use downbeat_client::types::{
    AuditEntry, BackfillRequest, Page, PageRequest, PauseKind, PauseRequest, RunStatus, RunsQuery,
};
use downbeat_e2e::*;
use support::{Database, SOON, Signer, finished, with_api, with_api_at};

#[tokio::test]
async fn the_client_lists_pauses_by_kind_and_name() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    assert!(client.pauses(&PageRequest::new()).await.unwrap().items.is_empty());

    let pause = PauseRequest::new("maintenance").until_resumed();
    client.pause(&PauseTarget::All, &pause).send().await.unwrap();
    client.pause(&PauseTarget::Job("echo".into()), &pause).send().await.unwrap();
    let first = client.pauses(&PageRequest::new().limit(1)).await.unwrap();
    assert_eq!((first.items[0].kind, first.items[0].name.as_str()), (PauseKind::All, "all"), "everything comes first");
    assert_eq!((first.items[0].pause.by.as_str(), first.items[0].pause.note.as_str()), ("local", "maintenance"));
    let cursor = first.next_cursor.expect("a second page");
    let second = client.pauses(&PageRequest::new().limit(1).cursor(cursor)).await.unwrap();
    assert_eq!((second.items[0].kind, second.items[0].name.as_str()), (PauseKind::Job, "echo"));

    client.resume(&PauseTarget::All).send().await.unwrap();
    client.resume(&PauseTarget::Job("echo".into())).send().await.unwrap();
    assert!(client.pauses(&PageRequest::new()).await.unwrap().items.is_empty());
}

#[tokio::test]
async fn previewing_a_pause_and_a_backfill_changes_nothing() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let pause = PauseRequest::new("maintenance").until_resumed();
    let paused = client.pause(&PauseTarget::Job("echo".into()), &pause).preview().await.unwrap();
    assert!(!paused.effects.is_empty(), "{paused:?}");
    let day = NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
    let backfill = client.start_backfill(&BackfillRequest::new("dated", day, day)).preview().await.unwrap();
    assert!(!backfill.effects.is_empty(), "{backfill:?}");

    assert!(client.pauses(&PageRequest::new()).await.unwrap().items.is_empty());
    assert!(client.backfills(None, &PageRequest::new()).await.unwrap().items.is_empty());
    assert!(client.audit(&PageRequest::new()).await.unwrap().items.is_empty());
}

#[tokio::test]
async fn runs_filters_by_status_and_an_input_with_special_characters() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let tricky = client.start("echo", &Text { text: "a&b c=d".into() }).send().await.unwrap().run_id();
    let plain = client.start("echo", &Text { text: "plain".into() }).send().await.unwrap().run_id();
    finished(&database.pool, tricky, SOON).await;
    finished(&database.pool, plain, SOON).await;

    let query = RunsQuery::new().job("echo").status(RunStatus::Succeeded).input("text", "a&b c=d");
    let page = client.runs(&query).await.unwrap();
    let found: Vec<_> = page.items.iter().map(|run| run.run_id).collect();
    assert_eq!(found, [tricky]);

    let first = client.runs(&RunsQuery::new().job("echo").limit(1)).await.unwrap();
    let cursor = first.next_cursor.clone().expect("a second page");
    let second = client.runs(&RunsQuery::new().job("echo").limit(1).cursor(cursor)).await.unwrap();
    assert_ne!(first.items[0].run_id, second.items[0].run_id);
}

#[tokio::test]
async fn the_audit_list_pages_by_cursor_and_still_by_before() {
    let database = Database::fresh().await;
    let (_app, client, listen) = with_api_at(&database).await;
    let signer = Signer::local(&format!("http://{listen}"));
    let pause = PauseRequest::new("for the audit").until_resumed();
    client.pause(&PauseTarget::All, &pause).send().await.unwrap();
    client.resume(&PauseTarget::All).send().await.unwrap();

    let first: Page<AuditEntry> = signer.get("/v1/audit?limit=1").await;
    let next = first.next_cursor.clone().expect("a second page");
    let by_cursor: Page<AuditEntry> = signer.get(&format!("/v1/audit?limit=1&cursor={next}")).await;
    let by_before: Page<AuditEntry> = signer.get(&format!("/v1/audit?limit=1&before={next}")).await;
    assert_ne!(by_cursor.items[0].audit_id, first.items[0].audit_id);
    assert_eq!(by_cursor.items[0].audit_id, by_before.items[0].audit_id);
    let through_client = client.audit(&PageRequest::new().limit(1).cursor(next.clone())).await.unwrap();
    assert_eq!(through_client.items[0].audit_id, by_cursor.items[0].audit_id);

    let refused = signer.send("GET", &format!("/v1/audit?cursor={next}&before={next}"), b"").await;
    assert_eq!(refused.status(), 400, "cursor and before together");
}
