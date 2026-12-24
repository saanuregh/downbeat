//! Product code outside a child is guarded: a panic while an input is decoded, hashed
//! or read at start, in a start preview's condition, in `on_event`, or in marking as succeeded,
//! costs only that call.

use crate::support;

use downbeat::InAppClient;
use downbeat::rpc::types::{ErrorCode, MarkSucceededRequest, OverrideRequest, Preview, StartRequest};
use downbeat::rpc::{Code, Request, methods};
use downbeat_e2e::{Text, definition, *};
use serde_json::json;
use support::rpc::{fresh_local_rpc, local_rpc_in, refusal};
use support::{App, Database, SOON, finished, pending_event};

#[tokio::test]
async fn a_condition_that_panics_in_a_start_preview_counts_as_false() {
    let (database, rpc) = fresh_local_rpc().await;
    let preview = |text: &str| rpc.start("panics_when_tested", &json!({ "text": text })).ignore_conditions().preview();

    let panicked: Preview = preview("panic").await.unwrap();
    assert_eq!(panicked.false_conditions, ["calm does not accept this input"], "{panicked:?}");
    let calm: Preview = preview("fine").await.unwrap();
    assert!(calm.false_conditions.is_empty(), "the API still answers after the panic: {calm:?}");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "a preview creates nothing");
}

#[tokio::test]
async fn an_output_that_panics_when_marked_as_succeeded_is_refused_cleanly() {
    let (database, rpc) = fresh_local_rpc().await;

    let failed = rpc.start("touchy_output", &json!({ "text": "fail" })).send().await.unwrap().run_id();
    assert_eq!(finished(&database.pool, failed, SOON).await.status, "failed");
    let mark = |text: &str| methods::RunsMarkSucceeded {
        id: failed,
        request: MarkSucceededRequest::new("by hand").output(json!({ "text": text })),
    };

    let refused = rpc.client.call(mark("panic")).await.unwrap_err();
    assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::BadInput)), "{refused}");
    assert!(refused.to_string().contains("panicked"), "the refusal says the decoding panicked: {refused}");
    let still: String =
        sqlx::query_scalar("SELECT status FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(failed)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(still, "failed");

    let marked = rpc.client.call(mark("fine")).await;
    assert!(marked.is_ok(), "the RPC still works after the panic: {marked:?}");
}

// Decoding and hashing an input at start. Its `one_at_a_time_per` field is read from the stored input,
// which runs no product code.
#[tokio::test]
async fn a_panic_while_an_input_is_started_is_an_error_and_the_server_keeps_working() {
    let (database, rpc) = fresh_local_rpc().await;

    for stage in ["decode", "identity"] {
        let refused = rpc.start("takes_fragile", &json!({ "stage": stage, "account": stage })).send().await;
        let refused = refused.unwrap_err();
        assert_eq!(refusal(&refused), (Code::Application, Some(ErrorCode::BadInput)), "{stage}: {refused}");
        assert!(
            refused.to_string().contains("panicked"),
            "{stage}: the answer says the input's code panicked: {refused}"
        );
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "no run was created for a panicking input");

    let fine = rpc.start("takes_fragile", &json!({ "stage": "fine", "account": "a" })).send().await.unwrap();
    let done = finished(&database.pool, fine.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "the server still starts and runs work: {}", done.reason);
}

// `on_event`, for a finished run and for an event. The test product's own callbacks cannot panic, so this hands
// delivery a definition with the same pipelines and callbacks that do.
#[tokio::test]
async fn a_callback_that_panics_costs_only_that_delivery() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // No server role, so nothing delivers the row before the test does.
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=2")]);
    let run = client.start(echo, Text { text: "delivered".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    app.stop();
    let event =
        pending_event(&database.pool, json!({ "event": "database_unreachable", "worker": "w" }), "0 seconds").await;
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
    panicking = panicking.on_event(|_: downbeat::EventDelivery| async move {
        assert!(std::hint::black_box(false), "on_event panics on purpose");
        Ok::<(), std::io::Error>(())
    });
    downbeat::measure::deliver_callbacks(&database.pool, panicking).await.expect("delivery survives the panics");
    let (finish_ahead, event_ahead) = pending().await;
    assert!((240.0..=360.0).contains(&finish_ahead), "the run comes round again in five minutes: {finish_ahead}");
    assert!((240.0..=360.0).contains(&event_ahead), "the event comes round again in five minutes: {event_ahead}");

    // A synchronous panic in the callback closure before returning its future is also caught, so
    // rows already delivered in the same batch are still cleared.
    let second_run = client.start(echo, Text { text: "delivered before sync panic".into() }).await.unwrap().run_id();
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=2")]);
    finished(&database.pool, second_run, SOON).await;
    app.stop();
    sqlx::query("UPDATE downbeat.run_delivery SET deliver_after = now()").execute(&database.pool).await.unwrap();
    let mut sync_panicking = definition_without_callbacks();
    sync_panicking = sync_panicking.on_event(move |delivery: downbeat::EventDelivery| {
        assert!(delivery.id != run.to_string(), "synchronous panic before returning future");
        async { Ok::<(), std::io::Error>(()) }
    });
    downbeat::measure::deliver_callbacks(&database.pool, sync_panicking)
        .await
        .expect("delivery survives synchronous panic");
    let second_cleared: bool =
        sqlx::query_scalar("SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = $1)")
            .bind(second_run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(second_cleared, "the healthy row in the same batch was still cleared");
}

// A `dates` rule of the product that panics is the product's failure, not the request's:
// `rule_failed`, wherever the rule is read.
#[tokio::test]
async fn a_panicking_dates_rule_answers_rule_failed() {
    let database = Database::fresh().await;
    let rpc = local_rpc_in(&database, ScheduleGroup::Rules).await;
    let date = downbeat::date!("2030-01-07");
    let start = |preview| Request::TasksStart {
        name: "on_a_panicking_rule".into(),
        request: StartRequest::default(),
        idempotency_key: None,
        preview,
    };
    let requests = [
        start(false),
        start(true),
        Request::OverridesAdd {
            request: OverrideRequest::new(["on_a_panicking_rule_dates_rule_panics"], date, "n"),
            preview: true,
        },
    ];
    for request in requests {
        let method = request.method();
        let error = rpc.client.call(request).await.unwrap_err();
        assert_eq!(refusal(&error), (Code::Application, Some(ErrorCode::RuleFailed)), "{method}: {error}");
        assert!(error.to_string().contains("panicked"), "{method}: {error}");
    }
}
