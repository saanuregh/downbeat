//! The RPC's rules for single calls: inputs are checked strictly and for size, previews tell the
//! truth, and "mark as succeeded" keeps the run's own choices.

use crate::support;

use downbeat::rpc::types::{Done, ErrorCode, MarkSucceededRequest, PauseKind, Preview, RunView};
use downbeat::rpc::{Code, Request};
use downbeat_e2e::*;
use serde_json::{Value, json};
use support::rpc::{LOCAL, input, local_rpc, refusal, refusal_message, start_call};
use support::{Database, SOON, finished, finished_job};

/// Posts one raw `method` call with `params`; it must be refused as invalid params. Answers its
/// message.
async fn invalid_params(rpc: &support::rpc::Rpc, method: &str, params: &Value) -> String {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
    let (status, answer) = rpc.post_as_caller(&body).await;
    assert_eq!(status, 200, "{method}: {answer}");
    assert_eq!(answer["error"]["code"], -32_602, "{method}: {answer}");
    answer["error"]["message"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn inputs_are_checked_strictly_and_for_size() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;

    // A field sent as null is not an unknown field.
    let with_null = rpc.start_job_with("echo", input(json!({ "text": "x", "note": null }))).await;
    assert_eq!(finished(&database.pool, with_null.run_id(), SOON).await.status, "succeeded");

    // An unknown field inside a nested value is found and named.
    let nested = json!([{ "text": "a" }, { "text": "b", "typo": 1 }]);
    let refused = rpc.refused(start_call("both", input(&nested))).await;
    assert_eq!(refusal(&refused), (Code::BadInput, Some(ErrorCode::BadInput)), "{refused}");
    assert!(refusal_message(&refused).contains("1.typo"), "{refused}");

    let huge = Text { text: "x".repeat(70 * 1024) };
    let too_large = rpc.refused(start_call("echo", input(&huge))).await;
    assert_eq!(refusal(&too_large), (Code::BadInput, Some(ErrorCode::BadInput)), "{too_large}");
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

#[tokio::test]
async fn resuming_a_pause_that_has_ended_is_a_conflict() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    sqlx::query(
        "INSERT INTO downbeat.pause (kind, name, until, paused_by, note)
         VALUES ('job', 'echo', now() - interval '1 minute', 'someone', 'over')",
    )
    .execute(&database.pool)
    .await
    .unwrap();
    let refused =
        rpc.refused(Request::PausesDelete { kind: PauseKind::Job, name: Some("echo".into()), preview: false }).await;
    assert_eq!(refusal(&refused), (Code::Conflict, Some(ErrorCode::Conflict)), "{refused}");
}

#[tokio::test]
async fn marking_as_succeeded_starts_children_unless_the_run_was_started_without_them() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let mark = MarkSucceededRequest::new("fixed by hand");

    let alone = rpc.start_job_with("panics", input(()).without_children()).await;
    assert_eq!(finished(&database.pool, alone.run_id(), SOON).await.status, "failed");
    rpc.call::<Done>(Request::RunsMarkSucceeded { id: alone.run_id(), request: mark.clone(), preview: false }).await;
    let marked = rpc.call::<RunView>(Request::RunsGet { id: alone.run_id() }).await;
    assert_eq!(marked.marked_by.as_deref(), Some(LOCAL));
    assert!(marked.marked_at.is_some(), "the run says when it was marked");

    let linked = rpc.start_job_with("panics", input(()).even_if_queued()).await;
    assert_eq!(finished(&database.pool, linked.run_id(), SOON).await.status, "failed");
    rpc.call::<Done>(Request::RunsMarkSucceeded { id: linked.run_id(), request: mark.clone(), preview: false }).await;

    let child = finished_job(&database.pool, "after_panics", SOON).await;
    let parents: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT unnest(parents) FROM downbeat.run_history WHERE run_id = $1")
            .bind(child.run_id)
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(parents, vec![linked.run_id()]);
    let children: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run_history WHERE job_name = 'after_panics'")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(children, 1, "only the run started with children gets one");
}

#[tokio::test]
async fn on_event_hears_of_every_finished_run() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let succeeded = rpc.start_job_with("echo", input(&Text { text: "told".into() })).await;
    let failed = rpc.start_job_with("panics", input(())).await;
    for (run, status) in [(succeeded.run_id(), "succeeded"), (failed.run_id(), "failed")] {
        finished(&database.pool, run, SOON).await;
        let file = rpc.app.finished_dir.join(run.to_string());
        let deadline = tokio::time::Instant::now() + SOON;
        while !file.exists() {
            assert!(tokio::time::Instant::now() < deadline, "on_event was not called for {run}");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
        assert_eq!(std::fs::read_to_string(file).unwrap(), status);
    }
    support::eventually(&database.pool, "SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery)", SOON).await;
}

#[tokio::test]
async fn on_event_hears_of_a_run_marked_as_succeeded_long_after_it_failed() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let failed = rpc.start_job_with("panics", input(())).await;
    finished(&database.pool, failed.run_id(), SOON).await;
    let read_when = |id: String, wanted: &'static str| {
        let file = rpc.app.finished_dir.join(id);
        async move {
            let deadline = tokio::time::Instant::now() + SOON;
            while std::fs::read_to_string(&file).ok().as_deref() != Some(wanted) {
                assert!(tokio::time::Instant::now() < deadline, "on_event never said {wanted}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    };
    read_when(failed.run_id().to_string(), "failed").await;

    sqlx::query("UPDATE downbeat.run_history SET finished_at = now() - interval '2 days' WHERE run_id = $1")
        .bind(failed.run_id())
        .execute(&database.pool)
        .await
        .unwrap();
    let mark = MarkSucceededRequest::new("fixed by hand");
    rpc.call::<Done>(Request::RunsMarkSucceeded { id: failed.run_id(), request: mark.clone(), preview: false }).await;
    read_when(format!("{}:marked", failed.run_id()), "succeeded").await;
}

#[tokio::test]
async fn a_request_with_a_field_it_does_not_have_is_refused_and_names_it() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    for (method, params, field) in [
        ("jobs.start", json!({ "name": "echo", "request": { "input": { "text": "x" }, "priorty": 5 } }), "priorty"),
        (
            "pauses.put",
            json!({ "kind": "job", "name": "echo",
                    "request": { "note": "n", "until_resumed": true, "untill": null } }),
            "untill",
        ),
        (
            "pauses.put",
            json!({ "kind": "all", "request": { "note": "n", "until_resumed": true, "scope": "all" } }),
            "scope",
        ),
    ] {
        let message = invalid_params(&rpc, method, &params).await;
        assert!(message.contains(&format!("unknown field `{field}`")), "{method}: {message}");
    }
    let changed: i64 =
        sqlx::query_scalar("SELECT (SELECT count(*) FROM downbeat.run) + (SELECT count(*) FROM downbeat.pause)")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(changed, 0, "a refused request changes nothing");
}

#[tokio::test]
async fn an_override_with_a_change_it_does_not_know_is_refused_and_names_it() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let body = json!({ "schedules": ["report"], "date": "2030-01-07", "change": "holiday", "note": "n" });
    let message = invalid_params(&rpc, "overrides.add", &json!({ "request": body })).await;
    assert!(message.contains("unknown variant `holiday`"), "{message}");
    let saved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_override").fetch_one(&database.pool).await.unwrap();
    assert_eq!(saved, 0, "a refused override is not saved");
}

// An override only turns a date off: `times` is refused as an unknown change and nothing is saved.
#[tokio::test]
async fn a_times_override_is_refused_as_an_unknown_change() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let body =
        json!({ "schedules": ["report"], "date": "2030-01-07", "change": "times", "times": ["10:00"], "note": "n" });
    let message = invalid_params(&rpc, "overrides.add", &json!({ "request": body })).await;
    assert!(message.contains("unknown variant `times`"), "{message}");
    let saved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.schedule_override").fetch_one(&database.pool).await.unwrap();
    assert_eq!(saved, 0, "a refused override is not saved");
}
