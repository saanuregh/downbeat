//! Previews: a preview changes nothing, makes the same input checks as the real request,
//! refuses what the action would refuse, and lists the conditions a start would ignore.

use crate::support;

use downbeat::rpc::types::{
    BackfillRequest, ErrorCode, MarkSucceededRequest, OverrideRequest, PauseKind, PauseRequest, Preview, StartRequest,
};
use std::fmt::Debug;

use downbeat::rpc::{Code, Previewable, methods};
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{Rpc, fresh_keyed_rpc, fresh_local_rpc, input, refusal};
use support::{SOON, finished, snapshot, sql};

type Refusal = (Code, Option<ErrorCode>);

/// How the preview of a call, and the call itself, are refused.
async fn both_refusals<M: Previewable + Clone + Debug>(rpc: &Rpc, method: M) -> (Refusal, Refusal) {
    let preview = refusal(&rpc.refused(method.clone().into_preview()).await);
    let real = refusal(&rpc.refused(method).await);
    (preview, real)
}

/// What `method` would do, with how it was written.
async fn previewed<M: Previewable + Debug>(rpc: &Rpc, method: M) -> (String, Preview) {
    let what = format!("{method:?}");
    (what, rpc.preview(method).await)
}

const BAD_INPUT: Refusal = (Code::Application, Some(ErrorCode::BadInput));

#[tokio::test]
async fn a_start_preview_refuses_an_input_that_does_not_decode() {
    let (_database, rpc) = fresh_keyed_rpc().await;

    let start = methods::TasksStart {
        name: "echo".into(),
        request: StartRequest::new(json!({ "text": 5 })),
        idempotency_key: None,
    };
    assert_eq!(both_refusals(&rpc, start).await, (BAD_INPUT, BAD_INPUT), "(preview, real request)");
}

#[tokio::test]
async fn a_mark_as_succeeded_preview_refuses_an_output_that_does_not_fit() {
    let (database, rpc) = fresh_keyed_rpc().await;
    let request = StartRequest::new(json!({ "text": "fail on purpose" }));
    let start = methods::TasksStart { name: "may_fail".into(), request, idempotency_key: None };
    let run = rpc.call(start).await.run_id();
    assert_eq!(finished(&database.pool, run, SOON).await.status, "failed");

    let mark = methods::RunsMarkSucceeded {
        id: run,
        request: MarkSucceededRequest::new("fixed by hand").output(json!({ "text": 5 })),
    };
    assert_eq!(both_refusals(&rpc, mark).await, (BAD_INPUT, BAD_INPUT), "(preview, real request)");
}

#[tokio::test]
async fn every_preview_changes_nothing() {
    let (database, rpc) = fresh_local_rpc().await;
    database.hold("echo").await;
    database.hold("dated").await;

    let failed = rpc.start_task("panics", ()).await.run_id();
    finished(&database.pool, failed, SOON).await;
    let queued = rpc.start_task("echo", Text { text: "held".into() }).await.run_id();
    let chain = rpc.run(queued).await.chain_id;
    let day = downbeat::date!("2030-01-07");
    let off = |date| OverrideRequest::new(["report"], date, "holiday");

    let before = snapshot(&database).await;
    let pause = || PauseRequest::new("testing").until_resumed();
    let backfill = BackfillRequest::new(
        "dated",
        day.checked_add(jiff::Span::new().days(7)).unwrap(),
        day.checked_add(jiff::Span::new().days(8)).unwrap(),
    );
    let start = |text: &str| methods::TasksStart {
        name: "echo".into(),
        request: input(json!({ "text": text })),
        idempotency_key: None,
    };
    let mut previews = vec![
        previewed(&rpc, start("new")).await,
        previewed(&rpc, start("held")).await,
        previewed(&rpc, methods::RunsCancel { id: queued }).await,
        previewed(&rpc, methods::RunsRetry { id: failed }).await,
        previewed(&rpc, methods::RunsMarkSucceeded { id: failed, request: MarkSucceededRequest::new("fixed") }).await,
        previewed(&rpc, methods::ChainsCancel { id: chain }).await,
        previewed(&rpc, methods::OverridesAdd { request: off(day.tomorrow().unwrap()) }).await,
        previewed(&rpc, methods::BackfillsStart { request: backfill }).await,
    ];
    let targets = |task| {
        [
            (PauseKind::Task, Some(task)),
            (PauseKind::Queue, Some("default")),
            (PauseKind::Schedule, Some("report")),
            (PauseKind::All, None),
        ]
        .into_iter()
        .map(|(kind, name)| (kind, name.map(String::from)))
    };
    for (kind, name) in targets("shout") {
        previews.push(previewed(&rpc, methods::PausesAdd { kind, name, request: pause() }).await);
    }

    for (what, preview) in previews {
        assert!(!preview.effects.is_empty(), "{what} says what it would do");
    }
    assert_eq!(snapshot(&database).await, before, "a preview changed the database");
}

#[tokio::test]
async fn a_preview_refuses_what_the_action_would_refuse() {
    let (database, rpc) = fresh_local_rpc().await;

    let done = rpc.start_task("shout", Text { text: "done".into() }).await;
    finished(&database.pool, done.run_id(), SOON).await;
    sql(
        &database,
        "UPDATE downbeat.chain SET cancelled_at = now(), cancelled_by = 'test'
          WHERE chain_id = (SELECT chain_id FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1)",
        done.run_id(),
    )
    .await;
    let conflict = (Code::Application, Some(ErrorCode::Conflict));
    let retry = methods::RunsRetry { id: done.run_id() };
    for refused in [rpc.refused(retry.clone()).await, rpc.refused(retry.into_preview()).await] {
        assert_eq!(refusal(&refused), conflict, "a cancelled chain is not retried, nor previewed: {refused}");
    }
}

#[tokio::test]
async fn an_override_of_a_schedule_named_twice_looks_at_it_once() {
    let (_database, rpc) = fresh_local_rpc().await;
    let request = OverrideRequest::new(["report", "report"], downbeat::date!("2030-01-07"), "holiday");
    let (_, preview) = previewed(&rpc, methods::OverridesAdd { request }).await;
    assert_eq!(preview.effects, ["report on 2030-01-07: 0 occurrence(s) instead of 2."]);
}
