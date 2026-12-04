//! Every real change through the RPC is audited by its caller.

use crate::support;

use chrono::NaiveDate;
use downbeat::rpc::Request;
use downbeat::rpc::types::{BackfillRequest, Done, MarkSucceededRequest, OverrideChange, OverrideRequest, PauseKind};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{LOCAL, Rpc, local_rpc, pause, resume, start_later, until_resumed};
use support::{Database, SOON, eventually, finished};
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

    let echoed = rpc.start_job("echo", Text { text: format!("by {actor}") }).await;
    audited("start").await;
    finished(&database.pool, echoed.run_id(), SOON).await;

    let later = start_later(rpc, "echo", json!({ "text": format!("later by {actor}") })).await;
    audited("start").await;
    let _: Done = rpc.call(Request::RunsCancel { id: later, preview: false }).await;
    audited("cancel_run").await;

    let failed = rpc.start_job("panics", ()).await;
    audited("start").await;
    finished(&database.pool, failed.run_id(), SOON).await;
    let retried: Done = rpc.call(Request::RunsRetry { id: failed.run_id(), preview: false }).await;
    audited("retry").await;
    finished(&database.pool, retried.run_id.expect("a retry names its run"), SOON).await;
    let note = MarkSucceededRequest::new("fixed by hand");
    let _: Done = rpc.call(Request::RunsMarkSucceeded { id: failed.run_id(), request: note, preview: false }).await;
    audited("mark_succeeded").await;

    let file = std::env::temp_dir().join(format!("told-{}", Uuid::new_v4()));
    std::fs::write(&file, "go").unwrap();
    let waiting = rpc.start_job("not_ready_when_told", Text { text: file.display().to_string() }).await;
    audited("start").await;
    eventually(
        &database.pool,
        &format!(
            "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND queued_because = 'not_ready')",
            waiting.run_id()
        ),
        SOON,
    )
    .await;
    let _: Done = rpc.call(Request::RunsCheckNow { id: waiting.run_id(), preview: false }).await;
    audited("check_now").await;
    let _ = std::fs::remove_file(&file);

    let later = start_later(rpc, "echo", json!({ "text": format!("chain by {actor}") })).await;
    audited("start").await;
    let chain: Uuid = sqlx::query_scalar("SELECT chain_id FROM downbeat.run WHERE run_id = $1")
        .bind(later)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    let _: Done = rpc.call(Request::ChainsCancel { id: chain, preview: false }).await;
    audited("cancel_chain").await;

    let _: Done = rpc.call(pause(PauseKind::Job, Some("shout"), until_resumed())).await;
    audited("pause_job").await;
    let _: Done = rpc.call(resume(PauseKind::Job, Some("shout"))).await;
    audited("resume_job").await;
    let _: Done = rpc.call(pause(PauseKind::All, None, until_resumed())).await;
    audited("pause_all").await;
    let _: Done = rpc.call(resume(PauseKind::All, None)).await;
    audited("resume_all").await;

    let request =
        OverrideRequest::new(["report"], NaiveDate::from_ymd_opt(2030, 1, 7).unwrap(), OverrideChange::Off, "holiday");
    let added: Done = rpc.call(Request::OverridesAdd { request, preview: false }).await;
    audited("add_override").await;
    let _: Done = rpc.call(Request::OverridesRemove { id: added.ids[0], preview: false }).await;
    audited("remove_override").await;

    // Held, so the backfill is still running when it is cancelled.
    database.hold("dated").await;
    let backfill = BackfillRequest::new(
        "dated",
        NaiveDate::from_ymd_opt(2030, 1, 7).unwrap(),
        NaiveDate::from_ymd_opt(2030, 1, 8).unwrap(),
    );
    let started: Done = rpc.call(Request::BackfillsStart { request: backfill, preview: false }).await;
    audited("start_backfill").await;
    let _: Done = rpc.call(Request::BackfillsCancel { id: started.id.expect("a backfill's id"), preview: false }).await;
    audited("cancel_backfill").await;
}

#[tokio::test]
async fn a_change_by_a_caller_acting_as_itself_is_audited_with_its_name_alone() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    audits_every_change(&database, &rpc, LOCAL).await;
}
