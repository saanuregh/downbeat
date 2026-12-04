//! Previews: a preview changes nothing, makes the same input checks as the real request (rule
//! 14.17), refuses what the action would refuse, and lists the conditions a start would ignore.

use crate::support;

use chrono::NaiveDate;
use downbeat::rpc::types::{
    BackfillRequest, Done, ErrorCode, MarkSucceededRequest, OverrideChange, OverrideRequest, PauseKind, PauseRequest,
    Preview, StartRequest, Started,
};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{Rpc, input, keyed_rpc, local_rpc, refusal};
use support::{Database, SOON, eventually, finished, sql};

type Refusal = (Code, Option<ErrorCode>);

/// How the preview of a request, and the request itself, are refused: `request` writes the call
/// with its `preview` flag.
async fn both_refusals(rpc: &Rpc, request: impl Fn(bool) -> Request) -> (Refusal, Refusal) {
    let preview = refusal(&rpc.refused(request(true)).await);
    let real = refusal(&rpc.refused(request(false)).await);
    (preview, real)
}

const BAD_INPUT: Refusal = (Code::BadInput, Some(ErrorCode::BadInput));

#[tokio::test]
async fn a_start_preview_refuses_an_input_that_does_not_decode() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    let start = |preview| Request::JobsStart {
        name: "echo".into(),
        request: StartRequest::new(json!({ "text": 5 })),
        idempotency_key: None,
        preview,
    };
    assert_eq!(both_refusals(&rpc, start).await, (BAD_INPUT, BAD_INPUT), "(preview, real request)");
}

#[tokio::test]
async fn a_mark_as_succeeded_preview_refuses_an_output_that_does_not_fit() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let request = StartRequest::new(json!({ "text": "fail on purpose" }));
    let start = Request::JobsStart { name: "may_fail".into(), request, idempotency_key: None, preview: false };
    let run = rpc.call::<Started>(start).await.run_id();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "failed");

    let mark = |preview| Request::RunsMarkSucceeded {
        id: run,
        request: MarkSucceededRequest::new("fixed by hand").output(json!({ "text": 5 })),
        preview,
    };
    assert_eq!(both_refusals(&rpc, mark).await, (BAD_INPUT, BAD_INPUT), "(preview, real request)");
}

#[tokio::test]
async fn a_preview_lists_the_conditions_a_start_would_ignore() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let preview: Preview = rpc
        .call::<Preview>(Request::JobsStart {
            name: "guarded".to_owned(),
            request: input(json!({ "n": -1 })).ignore_conditions(),
            idempotency_key: None,
            preview: true,
        })
        .await;
    assert_eq!(preview.false_conditions, vec!["only if 'positive'".to_owned()]);

    let started = rpc.start_job_with("guarded", input(json!({ "n": -1 })).ignore_conditions()).await;
    assert_eq!(finished(&database.pool, started.run_id(), SOON).await.status, "succeeded");
}

/// What a preview must not change: each table's rows, by the columns an action would change.
async fn snapshot(database: &Database) -> Vec<String> {
    let queries = [
        "SELECT count(*) || ':' || coalesce(md5(string_agg(run_id || status || run_at || coalesce(queued_because, '') || calls, ',' ORDER BY run_id)), '') FROM downbeat.run",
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
        previews.push(Request::PausesAdd { kind, name, request: pause(), preview: true });
    }
    for (kind, name) in targets("echo") {
        previews.push(Request::PausesRemove { kind, name, preview: true });
    }

    for request in previews {
        let what = format!("{request:?}");
        let preview: Preview = rpc.call(request).await;
        assert!(!preview.effects.is_empty(), "{what} says what it would do");
    }
    assert_eq!(snapshot(&database).await, before, "a preview changed the database");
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
        let resume = Request::PausesRemove { kind: PauseKind::Queue, name: Some("default".into()), preview };
        let resume = rpc.refused(resume).await;
        assert_eq!(refusal(&resume), conflict, "nothing paused is not resumed, nor previewed: {resume}");
    }
}
