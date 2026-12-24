//! Every real change through the RPC is audited by its caller.

use crate::support;

use downbeat::rpc::methods;
use downbeat::rpc::types::{
    AuditAction, BackfillRequest, Done, MarkSucceededRequest, OverrideRequest, PageRequest, PauseKind,
};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{CALLER, Rpc, fresh_keyed_rpc, pause, resume, start_later, until_resumed};
use support::{Database, SOON, chain_of, finished, until_run};
use uuid::Uuid;

/// Does every kind of real change through `rpc`, checking after each that it wrote an audit row
/// for that action naming `actor`, and no row naming anyone else.
async fn audits_every_change(database: &Database, rpc: &Rpc, actor: &str) {
    let mut seen: i64 = sqlx::query_scalar("SELECT coalesce(max(audit_id), 0) FROM downbeat.audit")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    let mut audited = async |action: &str| {
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT audit_id, actor, action FROM downbeat.audit WHERE audit_id > $1 AND action <> 'event' ORDER BY audit_id",
        )
        .bind(seen)
        .fetch_all(&database.pool)
        .await
        .unwrap();
        assert!(rows.iter().any(|(_, _, done)| done == action), "no audit row for {action}: {rows:?}");
        assert!(rows.iter().all(|(_, by, _)| by == actor), "{action} was audited as someone else: {rows:?}");
        seen = rows.last().map_or(seen, |row| row.0);
    };

    let echoed = rpc.start_task("echo", Text { text: format!("by {actor}") }).await;
    audited("start").await;
    finished(&database.pool, echoed.run_id(), SOON).await;

    let later = start_later(rpc, "echo", json!({ "text": format!("later by {actor}") })).await;
    audited("start").await;
    let _: Done = rpc.call(methods::RunsCancel { id: later }).await;
    audited("cancel_run").await;

    let failed = rpc.start_task("panics", ()).await;
    audited("start").await;
    finished(&database.pool, failed.run_id(), SOON).await;
    let retried: Done = rpc.call(methods::RunsRetry { id: failed.run_id() }).await;
    audited("retry").await;
    finished(&database.pool, retried.run_id.expect("a retry names its run"), SOON).await;
    let note = MarkSucceededRequest::new("fixed by hand");
    let _: Done = rpc.call(methods::RunsMarkSucceeded { id: failed.run_id(), request: note }).await;
    audited("mark_succeeded").await;

    let file = std::env::temp_dir().join(format!("told-{}", Uuid::new_v4()));
    std::fs::write(&file, "go").unwrap();
    let waiting = rpc.start_task("not_ready_when_told", Text { text: file.display().to_string() }).await;
    audited("start").await;
    until_run(&database.pool, waiting.run_id(), "queued_because = 'not_ready'").await;
    let _: Done = rpc.call(methods::RunsCheckNow { id: waiting.run_id() }).await;
    audited("check_now").await;
    let _ = std::fs::remove_file(&file);

    let later = start_later(rpc, "echo", json!({ "text": format!("chain by {actor}") })).await;
    audited("start").await;
    let chain = chain_of(database, later).await;
    let _: Done = rpc.call(methods::ChainsCancel { id: chain }).await;
    audited("cancel_chain").await;

    let _: Done = rpc.call(pause(PauseKind::Task, Some("shout"), until_resumed())).await;
    audited("pause").await;
    let _: Done = rpc.call(resume(PauseKind::Task, Some("shout"))).await;
    audited("resume").await;
    let _: Done = rpc.call(pause(PauseKind::All, None, until_resumed())).await;
    audited("pause").await;
    let _: Done = rpc.call(resume(PauseKind::All, None)).await;
    audited("resume").await;

    let request = OverrideRequest::new(["report"], downbeat::date!("2030-01-07"), "holiday");
    let added: Done = rpc.call(methods::OverridesAdd { request }).await;
    audited("add_override").await;
    let _: Done = rpc.call(methods::OverridesRemove { id: added.ids[0] }).await;
    audited("remove_override").await;

    // Held, so the backfill is still running when it is cancelled.
    database.hold("dated").await;
    let backfill = BackfillRequest::new("dated", downbeat::date!("2030-01-07"), downbeat::date!("2030-01-08"));
    let started: Done = rpc.call(methods::BackfillsStart { request: backfill }).await;
    audited("start_backfill").await;
    let backfill = started.id.expect("a backfill's id");
    let _: Done = rpc.call(methods::BackfillsCancel { id: backfill }).await;
    audited("cancel_backfill").await;
    let named: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM downbeat.audit WHERE detail->>'backfill_id' = $1::text AND action LIKE '%_backfill'",
    )
    .bind(backfill)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(named, 2, "its start and its cancel name the backfill");
}

#[tokio::test]
async fn every_change_is_audited_under_its_caller() {
    let (database, rpc) = fresh_keyed_rpc().await;
    audits_every_change(&database, &rpc, CALLER).await;
}

#[tokio::test]
async fn a_queue_s_pause_and_resume_name_the_queue() {
    let (_database, rpc) = fresh_keyed_rpc().await;
    let _: Done = rpc.call(pause(PauseKind::Queue, Some("default"), until_resumed())).await;
    let _: Done = rpc.call(resume(PauseKind::Queue, Some("default"))).await;

    let page = rpc.call(methods::AuditList { page: PageRequest::new() }).await;

    let queues: Vec<_> = page.items.iter().map(|entry| (entry.action, entry.detail["queue"].as_str())).collect();
    assert_eq!(queues, [(AuditAction::Resume, Some("default")), (AuditAction::Pause, Some("default"))]);
}

#[tokio::test]
async fn audit_pagination_continues_even_if_the_cursor_row_was_pruned() {
    let (database, rpc) = fresh_keyed_rpc().await;
    for index in 1..=4 {
        sqlx::query(
            "INSERT INTO downbeat.audit (at, actor, action, detail)
             VALUES (now() - make_interval(mins => $1), $2, 'pause', '{}'::jsonb)",
        )
        .bind(10 - index)
        .bind(format!("actor-{index}"))
        .execute(&database.pool)
        .await
        .unwrap();
    }

    let first = rpc.call(methods::AuditList { page: PageRequest { limit: Some(2), cursor: None } }).await;
    assert_eq!(first.items.iter().map(|entry| entry.actor.as_str()).collect::<Vec<_>>(), ["actor-4", "actor-3"]);
    let cursor = first.next_cursor.expect("a cursor for the second page");
    let pruned_id = first.items[1].audit_id;

    sqlx::query("DELETE FROM downbeat.audit WHERE audit_id = $1")
        .bind(pruned_id)
        .execute(&database.pool)
        .await
        .unwrap();

    let second = rpc.call(methods::AuditList { page: PageRequest { limit: Some(2), cursor: Some(cursor) } }).await;
    assert_eq!(second.items.iter().map(|entry| entry.actor.as_str()).collect::<Vec<_>>(), ["actor-2", "actor-1"]);

    // Legacy integer cursors also stay readable when the referenced row was pruned.
    let legacy = rpc
        .call(methods::AuditList { page: PageRequest { limit: Some(2), cursor: Some(pruned_id.to_string()) } })
        .await;
    assert_eq!(legacy.items.iter().map(|entry| entry.actor.as_str()).collect::<Vec<_>>(), ["actor-2", "actor-1"]);
}
