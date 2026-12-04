//! Product code outside a child is guarded (spec 10.1): a panic while an input is decoded, hashed
//! or read at start, in a start preview's condition or need, in `on_event`, or in marking as
//! succeeded, costs only that call.

use crate::support;

use downbeat::InAppClient;
use downbeat::rpc::types::{
    Done, ErrorCode, MarkSucceededRequest, OverrideChange, OverrideRequest, PauseKind, PauseRequest, Preview,
    StartRequest,
};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::{Text, definition, *};
use serde_json::json;
use support::rpc::{local_rpc, local_rpc_in, refusal};
use support::{App, Database, SOON, finished};

#[tokio::test]
async fn a_condition_that_panics_in_a_start_preview_counts_as_false() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let preview = |text: &str| rpc.start("panics_when_tested", &json!({ "text": text })).ignore_conditions().preview();

    let panicked: Preview = preview("panic").await.unwrap();
    assert_eq!(panicked.false_conditions, ["only if 'calm'"], "{panicked:?}");
    let calm: Preview = preview("fine").await.unwrap();
    assert!(calm.false_conditions.is_empty(), "the API still answers after the panic: {calm:?}");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(runs, 0, "a preview creates nothing");
}

#[tokio::test]
async fn an_output_that_panics_when_marked_as_succeeded_is_refused_cleanly() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    let failed = rpc.start("touchy_output", &json!({ "text": "fail" })).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, failed, SOON).await.status, "failed");
    let mark = |text: &str| Request::RunsMarkSucceeded {
        id: failed,
        request: MarkSucceededRequest::new("by hand").output(json!({ "text": text })),
        preview: false,
    };

    let refused = rpc.client.call(mark("panic")).await.unwrap_err();
    assert_eq!(refusal(&refused), (Code::BadInput, Some(ErrorCode::BadInput)), "{refused}");
    assert!(refused.to_string().contains("panicked"), "the refusal says the decoding panicked: {refused}");
    let still: String = sqlx::query_scalar("SELECT status FROM downbeat.run_history WHERE run_id = $1")
        .bind(failed)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(still, "failed");

    let marked = rpc.client.call_as::<Done>(mark("fine")).await;
    assert!(marked.is_ok(), "the RPC still works after the panic: {marked:?}");
}

// 10.1: decoding, hashing and reading `one_per` of an input at start.
#[tokio::test]
async fn a_panic_while_an_input_is_started_is_an_error_and_the_server_keeps_working() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    for stage in ["decode", "identity", "one_per"] {
        let refused = rpc.start("takes_fragile", &json!({ "stage": stage, "account": stage })).send().await;
        let refused = refused.unwrap_err();
        assert_eq!(refusal(&refused), (Code::BadInput, Some(ErrorCode::BadInput)), "{stage}: {refused}");
        assert!(
            refused.to_string().contains("panicked"),
            "{stage}: the answer says the input's code panicked: {refused}"
        );
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(runs, 0, "no run was created for a panicking input");

    let fine = rpc.start("takes_fragile", &json!({ "stage": "fine", "account": "a" })).send().await.unwrap();
    let done = finished(&database.pool, fine.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "the server still starts and runs work: {}", done.reason);
}

// 10.1: a start preview's `done_for` closure.
#[tokio::test]
async fn a_need_closure_that_panics_in_a_start_preview_counts_as_unmet() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let echoed = rpc.start("echo", &json!({ "text": "fine" })).send().await.unwrap();
    assert_eq!(finished(&database.pool, echoed.run_id(), SOON).await.status, "succeeded");
    let preview = |text: &str| rpc.start("has_a_fragile_need", &json!({ "text": text })).ignore_conditions().preview();

    let panicked: Preview = preview("panic").await.unwrap();
    assert_eq!(panicked.false_conditions, ["needs echo"], "{panicked:?}");
    let met: Preview = preview("fine").await.unwrap();
    assert!(met.false_conditions.is_empty(), "the API still answers, and the need is met: {met:?}");
    // Only the previewed job: echo's linked children may still be running.
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE job_name = 'has_a_fragile_need'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "a preview creates nothing");
}

// 10.1: `on_event`, for a finished run and for an event. The test product's own callbacks cannot panic, so this hands
// delivery a definition with the same pipelines and callbacks that do.
#[tokio::test]
async fn a_callback_that_panics_costs_only_that_delivery() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // No server role, so nothing delivers the row before the test does.
    let app = App::with(&database, &["worker", "--queues", "default=2"], "test");
    let run = client.start(echo, Text { text: "delivered".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    app.stop();
    let event: i64 = sqlx::query_scalar(
        "WITH a AS (INSERT INTO downbeat.audit (at, actor, action, detail)
         VALUES (now(), 'test', 'event', '{\"event\": \"database_unreachable\", \"worker\": \"w\"}') RETURNING audit_id),
         d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
         SELECT audit_id FROM a",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    let pending = async || -> (f64, f64) {
        sqlx::query_as(
            "SELECT extract(epoch FROM (SELECT deliver_after FROM downbeat.run_delivery WHERE run_id = $1) - now())::float8,
                    extract(epoch FROM (SELECT deliver_after FROM downbeat.event_delivery WHERE audit_id = $2) - now())::float8",
        )
        .bind(run)
        .bind(event)
        .fetch_one(&database.pool)
        .await
        .unwrap()
    };

    let mut panicking = definition_without_callbacks();
    panicking.on_event(|_: downbeat::EventDelivery| async move {
        assert!(std::hint::black_box(false), "on_event panics on purpose");
        Ok::<(), std::io::Error>(())
    });
    downbeat::measure::deliver_callbacks(&database.pool, panicking).await.expect("delivery survives the panics");
    let (finish_ahead, event_ahead) = pending().await;
    assert!((240.0..=360.0).contains(&finish_ahead), "the run comes round again in five minutes: {finish_ahead}");
    assert!((240.0..=360.0).contains(&event_ahead), "the event comes round again in five minutes: {event_ahead}");
}

// 10.1: a day rule or `.dates` rule of the product that fails is the product's failure, not the
// request's: `rule_failed`, wherever the rule is read.
#[tokio::test]
async fn a_failing_day_rule_or_dates_rule_answers_rule_failed() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, "rules").await;
    let until = chrono::Utc::now() + chrono::TimeDelta::days(2);
    let date = chrono::NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
    let start = |preview| Request::JobsStart {
        name: "dated_on_a_broken_calendar".into(),
        request: StartRequest::default(),
        idempotency_key: None,
        preview,
    };
    let requests = [
        start(false),
        start(true),
        Request::OverridesAdd {
            request: OverrideRequest::new(["day_rule_fails"], date, OverrideChange::Off, "n"),
            preview: true,
        },
        Request::PausesAdd {
            kind: PauseKind::Schedule,
            name: Some("day_rule_fails".into()),
            request: PauseRequest::new("n").until(until),
            preview: true,
        },
    ];
    for request in requests {
        let method = request.method();
        let error = rpc.client.call(request).await.unwrap_err();
        assert_eq!(refusal(&error), (Code::Failed, Some(ErrorCode::RuleFailed)), "{method}: {error}");
        assert!(error.to_string().contains("did not load"), "{method}: {error}");
    }
}
