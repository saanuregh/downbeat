//! Rules of the RPC: who a run was started by, why a queued run waits, what "check now" accepts,
//! that a preview changes nothing, and that every real change is audited by its caller.

use crate::support;

use chrono::{NaiveDate, Utc};
use downbeat::rpc::types::{
    BackfillRequest, Done, ErrorCode, MarkSucceededRequest, OverrideChange, OverrideRequest, Page, PauseKind,
    PauseRequest, Preview, QueuedBecause, RunView, RunsQuery,
};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{LOCAL, Rpc, input, local_rpc, local_rpc_without_worker, pause, refusal, resume};
use support::{Database, SOON, eventually, finished};
use uuid::Uuid;

/// Starts a job with a `not_before` an hour from now.
async fn start_later(rpc: &Rpc, job: &str, value: serde_json::Value) -> Uuid {
    let later = Utc::now() + chrono::TimeDelta::hours(1);
    rpc.start_job_with(job, input(value).not_before(later)).await.run_id()
}

async fn queued_because(rpc: &Rpc, run: Uuid) -> &'static str {
    rpc.run(run).await.queued_because.map_or("", QueuedBecause::as_str)
}

async fn sql(database: &Database, statement: &'static str, run: Uuid) {
    sqlx::query(statement).bind(run).execute(&database.pool).await.unwrap();
}

fn until_resumed() -> PauseRequest {
    PauseRequest::new("testing").until_resumed()
}

#[tokio::test]
async fn a_caller_starts_programs() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let own = rpc.start_job("echo", Text { text: "itself".into() }).await;

    assert_eq!(finished(&database.pool, own.run_id(), SOON).await.started_by, "program");
}

#[tokio::test]
async fn a_queued_run_reports_a_pause_first_then_its_stored_reason_while_due_later_then_no_free_worker() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;

    let later = start_later(&rpc, "echo", json!({ "text": "later" })).await;
    assert_eq!(queued_because(&rpc, later).await, "scheduled_later");

    let _: Done = rpc.call(pause(PauseKind::Job, Some("echo"), until_resumed())).await;
    assert_eq!(queued_because(&rpc, later).await, "paused", "a pause comes before a stored reason");
    let _: Done = rpc.call(pause(PauseKind::All, None, until_resumed())).await;
    let _: Done = rpc.call(resume(PauseKind::Job, Some("echo"))).await;
    assert_eq!(queued_because(&rpc, later).await, "paused", "a pause of everything holds it too");
    let _: Done = rpc.call(resume(PauseKind::All, None)).await;
    assert_eq!(queued_because(&rpc, later).await, "scheduled_later");

    let now = rpc.start_job("echo", Text { text: "now".into() }).await;
    assert_eq!(queued_because(&rpc, now.run_id()).await, "no_free_worker");

    sql(
        &database,
        "UPDATE downbeat.run SET queued_because = 'not_ready', queued_reason = 'told', run_at = now() + interval '1 hour'
          WHERE run_id = $1",
        now.run_id(),
    )
    .await;
    assert_eq!(queued_because(&rpc, now.run_id()).await, "not_ready");
    sql(&database, "UPDATE downbeat.run SET run_at = now() - interval '1 minute' WHERE run_id = $1", now.run_id())
        .await;
    assert_eq!(
        queued_because(&rpc, now.run_id()).await,
        "no_free_worker",
        "a stored reason stands only while the run is due later"
    );
}

#[tokio::test]
async fn a_run_waiting_for_its_turn_says_so_before_its_stored_reason_and_after_a_pause() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let holder = rpc.start_job("single", Seconds { seconds: 30 }).await;
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND calls > 0)", holder.run_id()),
        SOON,
    )
    .await;
    let waiting = start_later(&rpc, "single", json!({ "seconds": 1 })).await;
    assert_eq!(queued_because(&rpc, waiting).await, "waiting_turn");

    let _: Done = rpc.call(pause(PauseKind::Job, Some("single"), until_resumed())).await;
    assert_eq!(queued_because(&rpc, waiting).await, "paused");
}

#[tokio::test]
async fn check_now_calls_a_run_that_is_not_ready_again_at_once() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let file = std::env::temp_dir().join(format!("told-{}", Uuid::new_v4()));
    std::fs::write(&file, "go").unwrap();
    let run = rpc.start_job("not_ready_when_told", Text { text: file.display().to_string() }).await;
    let waiting = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND state = 'queued' AND queued_because = 'not_ready')",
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

/// What a preview must not change: each table's rows, by the columns an action would change.
async fn snapshot(database: &Database) -> Vec<String> {
    let queries = [
        "SELECT count(*) || ':' || coalesce(md5(string_agg(run_id || state || run_at || coalesce(queued_because, '') || calls, ',' ORDER BY run_id)), '') FROM downbeat.run",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(run_id || status, ',' ORDER BY run_id)), '') FROM downbeat.run_history",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(chain_id || coalesce(cancelled_at::text, ''), ',' ORDER BY chain_id)), '') FROM downbeat.chain",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(kind || name || coalesce(until::text, '') || paused_by, ',' ORDER BY kind, name)), '') FROM downbeat.pause",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(override_id || change || date, ',' ORDER BY override_id)), '') FROM downbeat.schedule_override",
        "SELECT count(*) || ':' || coalesce(md5(string_agg(backfill_id || state || reached || coalesce(current_chain_id::text, ''), ',' ORDER BY backfill_id)), '') FROM downbeat.backfill",
        "SELECT count(*)::text FROM downbeat.audit WHERE action <> 'event'",
    ];
    let mut rows = Vec::new();
    for query in queries {
        rows.push(sqlx::query_scalar(query).fetch_one(&database.pool).await.unwrap());
    }
    rows
}

#[tokio::test]
async fn every_preview_changes_nothing() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    database.hold("echo").await;
    database.hold("dated").await;

    let failed = rpc.start_job("panics", ()).await.run_id();
    finished(&database.pool, failed, SOON).await;
    let queued = rpc.start_job("echo", Text { text: "held".into() }).await.run_id();
    let chain = rpc.run(queued).await.chain_id;
    // As if it had said "not ready": "check now" applies to it, and the pause keeps it queued.
    sqlx::query("UPDATE downbeat.run SET queued_because = 'not_ready' WHERE run_id = $1")
        .bind(queued)
        .execute(&database.pool)
        .await
        .unwrap();
    let day = NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
    let off = |date| OverrideRequest::new(["report"], date, OverrideChange::Off, "holiday");
    let added: Done = rpc.call(Request::OverridesAdd { request: off(day), preview: false }).await;
    let override_id = added.ids[0];
    let backfill = BackfillRequest::new("dated", day, day.succ_opt().unwrap());
    let started: Done = rpc.call(Request::BackfillsStart { request: backfill, preview: false }).await;
    let backfill_id = started.id.expect("a backfill's id");
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.backfill WHERE current_chain_id IS NOT NULL)",
        SOON,
    )
    .await;
    eventually(
        &database.pool,
        "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run WHERE job_name NOT IN ('echo', 'dated'))",
        SOON,
    )
    .await;
    // A resume's preview, like the resume, needs something paused.
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, paused_by, note)
         VALUES ('queue', 'default', 'test', 'held'), ('schedule', 'report', 'test', 'held'), ('all', 'all', 'test', 'held')",
    )
    .execute(&database.pool)
    .await
    .unwrap();

    let before = snapshot(&database).await;
    let pause = || PauseRequest::new("testing").until_resumed();
    let backfill = BackfillRequest::new("dated", day + chrono::TimeDelta::days(7), day + chrono::TimeDelta::days(8));
    let start = |text: &str| Request::JobsStart {
        name: "echo".into(),
        request: input(json!({ "text": text })),
        idempotency_key: None,
        preview: true,
    };
    let mut previews = vec![
        start("new"),
        start("held"),
        Request::RunsCancel { id: queued, preview: true },
        Request::RunsRetry { id: failed, preview: true },
        Request::RunsMarkSucceeded { id: failed, request: MarkSucceededRequest::new("fixed"), preview: true },
        Request::RunsCheckNow { id: queued, preview: true },
        Request::ChainsCancel { id: chain, preview: true },
        Request::OverridesAdd { request: off(day.succ_opt().unwrap()), preview: true },
        Request::BackfillsStart { request: backfill, preview: true },
        Request::BackfillsCancel { id: backfill_id, preview: true },
        Request::OverridesRemove { id: override_id, preview: true },
    ];
    let targets = |job| {
        [
            (PauseKind::Job, Some(job)),
            (PauseKind::Queue, Some("default")),
            (PauseKind::Schedule, Some("report")),
            (PauseKind::All, None),
        ]
        .into_iter()
        .map(|(kind, name)| (kind, name.map(String::from)))
    };
    for (kind, name) in targets("shout") {
        previews.push(Request::PausesPut { kind, name, request: pause(), preview: true });
    }
    for (kind, name) in targets("echo") {
        previews.push(Request::PausesDelete { kind, name, preview: true });
    }

    for request in previews {
        let what = format!("{request:?}");
        let preview: Preview = rpc.call(request).await;
        assert!(!preview.effects.is_empty(), "{what} says what it would do");
    }
    assert_eq!(snapshot(&database).await, before, "a preview changed the database");
}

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

#[tokio::test]
async fn a_queued_because_filter_pages_past_the_runs_it_drops() {
    let database = Database::fresh().await;
    let rpc = local_rpc_without_worker(&database).await;

    let later = start_later(&rpc, "echo", json!({ "text": "later" })).await;
    for n in 0..3 {
        rpc.start_job("echo", Text { text: format!("now {n}") }).await;
    }

    let mut found = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let mut query = RunsQuery::new().queued_because(QueuedBecause::ScheduledLater).limit(2);
        if let Some(cursor) = &cursor {
            query = query.cursor(cursor.clone());
        }
        let page: Page<RunView> = rpc.call(Request::RunsList(query)).await;
        found.extend(page.items.into_iter().map(|run| run.run_id));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(found, vec![later]);
}

#[tokio::test]
async fn a_name_with_a_space_or_a_slash_is_looked_up_as_it_is() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    for name in ["no such job", "no/such?job"] {
        let refused = rpc.refused(Request::JobsGet { name: name.into() }).await;
        assert_eq!(refusal(&refused), (Code::NotFound, Some(ErrorCode::NotFound)), "{name}: {refused}");
        assert!(refused.to_string().contains(name), "{refused}");
    }
}

#[tokio::test]
async fn a_preview_refuses_what_the_action_would_refuse() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let done = rpc.start_job("shout", Text { text: "done".into() }).await;
    finished(&database.pool, done.run_id(), SOON).await;
    sql(
        &database,
        "UPDATE downbeat.chain SET cancelled_at = now(), cancelled_by = 'test'
          WHERE chain_id = (SELECT chain_id FROM downbeat.run_history WHERE run_id = $1)",
        done.run_id(),
    )
    .await;
    let conflict = (Code::Conflict, Some(ErrorCode::Conflict));
    for preview in [false, true] {
        let retry = rpc.refused(Request::RunsRetry { id: done.run_id(), preview }).await;
        assert_eq!(refusal(&retry), conflict, "a cancelled chain is not retried, nor previewed: {retry}");
        let resume = Request::PausesDelete { kind: PauseKind::Queue, name: Some("default".into()), preview };
        let resume = rpc.refused(resume).await;
        assert_eq!(refusal(&resume), conflict, "nothing paused is not resumed, nor previewed: {resume}");
    }
}
