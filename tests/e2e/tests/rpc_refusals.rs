//! Calls a method refuses: starts it cannot accept, a mark as succeeded that does not apply, params
//! it does not take, and filter words outside their set.

use crate::support;

use downbeat::rpc::types::{
    ErrorCode, MarkSucceededRequest, Page, RunStatus, RunView, RunsQuery, StartRequest, Started, StartedBy,
};
use downbeat::rpc::{Code, Request};
use serde_json::{Value, json};
use support::rpc::{Rpc, keyed_rpc, refusal};
use support::{Database, SOON, finished};
use uuid::Uuid;

fn start(name: &str, request: StartRequest) -> Request {
    Request::JobsStart { name: name.into(), request, idempotency_key: None, preview: false }
}

async fn started(rpc: &Rpc, name: &str, input: Value) -> Uuid {
    rpc.call::<Started>(start(name, StartRequest::new(input))).await.run_id()
}

fn mark_succeeded(id: Uuid, output: Value) -> Request {
    let request = MarkSucceededRequest::new("by hand").output(output);
    Request::RunsMarkSucceeded { id, request, preview: false }
}

#[tokio::test]
async fn a_dry_run_of_a_job_without_dry_run_support_or_a_start_of_an_unknown_job_is_refused() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let dry = StartRequest::new(json!({ "text": "x" })).dry_run();
    assert_eq!(refusal(&rpc.refused(start("echo", dry)).await), (Code::BadInput, Some(ErrorCode::BadInput)));
    let plain = StartRequest::new(json!({ "text": "x" }));
    let unknown = rpc.refused(start("no_such_job", plain)).await;
    assert_eq!(refusal(&unknown), (Code::NotFound, Some(ErrorCode::NotFound)));
}

#[tokio::test]
async fn mark_as_succeeded_needs_a_failed_run_and_an_output_of_the_jobs_type() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;

    let succeeded = started(&rpc, "echo", json!({ "text": "fine" })).await;
    assert_eq!(finished(&database.pool, succeeded, SOON).await.status, "succeeded");
    let refused = rpc.refused(mark_succeeded(succeeded, json!({ "text": "fine" }))).await;
    assert_eq!(refusal(&refused), (Code::Conflict, Some(ErrorCode::Conflict)), "a run that did not fail");

    let failed = started(&rpc, "exits", json!({ "code": 1, "output": "" })).await;
    assert_eq!(finished(&database.pool, failed, SOON).await.status, "failed");
    let refused = rpc.refused(mark_succeeded(failed, json!(5))).await;
    assert_eq!(refusal(&refused), (Code::BadInput, Some(ErrorCode::BadInput)), "an output that is not a Text");
    let still_failed: String = sqlx::query_scalar("SELECT status FROM downbeat.run_history WHERE run_id = $1")
        .bind(failed)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(still_failed, "failed");
}

// A list refuses a parameter it does not take, so a misspelt or retired one is never ignored.
#[tokio::test]
async fn the_audit_and_the_calendar_refuse_a_parameter_they_do_not_take() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    for params in [r#""audit.list","params":{"before":5}"#, r#""calendar.get","params":{"data":"2030-01-07"}"#] {
        let (_, answer) = rpc.post_as_caller(&format!(r#"{{"jsonrpc":"2.0","id":1,"method":{params}}}"#)).await;
        assert_eq!(answer["error"]["code"], -32_602, "{params}: {answer}");
    }
    let date = chrono::NaiveDate::from_ymd_opt(2030, 1, 7);
    rpc.call::<Value>(Request::CalendarGet { date }).await;
}

// A start names a date only for a dated job; an undated job's start refuses one rather than
// silently dropping it, through the job and through its schedule.
#[tokio::test]
async fn a_date_for_an_undated_job_is_refused() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let date = chrono::NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
    let dated = StartRequest::new(json!({ "text": "x" })).for_date(date);
    for preview in [false, true] {
        let request =
            Request::JobsStart { name: "echo".into(), request: dated.clone(), idempotency_key: None, preview };
        let error = rpc.refused(request).await;
        assert_eq!(refusal(&error), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "preview {preview}");
        assert!(error.to_string().contains("for_date"), "{error}");
    }
    let schedule = Request::SchedulesRunNow {
        name: "report".into(),
        request: StartRequest::default().for_date(date),
        idempotency_key: None,
        preview: false,
    };
    let error = rpc.refused(schedule).await;
    assert_eq!(refusal(&error), (Code::InvalidParams, Some(ErrorCode::BadRequest)), "a schedule of an undated job");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(runs, 0, "nothing was started");
}

#[tokio::test]
async fn a_misspelt_preview_parameter_is_refused_instead_of_acting() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "pauses.put", "params": {
        "kind": "job", "name": "echo", "request": { "note": "maintenance", "until_resumed": true }, "preveiw": true
    } });
    let (_, answer) = rpc.post_as_caller(&body.to_string()).await;
    assert_eq!(answer["error"]["code"], -32_602, "a misspelt preview must not pause for real: {answer}");
    let paused: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM downbeat.pause WHERE kind = 'job' AND name = 'echo')")
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert!(!paused, "nothing was paused");
}

// A list's filter word outside its set is refused, so `status=faild` never reads as "no failures".
#[tokio::test]
async fn the_runs_list_refuses_a_filter_word_outside_its_set() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    for (name, word) in [
        ("status", "faild"),
        ("status", "unknown"),
        ("queued_because", "no_worker"),
        ("skipped_because", "nope"),
        ("failed_because", "melted"),
        ("started_by", "robot"),
    ] {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "runs.list", "params": { name: word } });
        let (_, answer) = rpc.post_as_caller(&body.to_string()).await;
        assert_eq!(answer["error"]["code"], -32_602, "{name}={word}: {answer}");
    }
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "runs.list", "params": { "status": "faild" } });
    let (_, answer) = rpc.post_as_caller(&body.to_string()).await;
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(message.contains("`succeeded`"), "names the words it takes: {answer}");
    let query = RunsQuery::new().status(RunStatus::Failed).started_by(StartedBy::Person);
    rpc.call::<Page<RunView>>(Request::RunsList(query)).await;
}

// A stored word the engine does not know is an error, not a run shown with an "unknown" reason.
#[tokio::test]
async fn a_stored_word_outside_its_set_reads_as_unknown() {
    let database = Database::fresh().await;
    let rpc = keyed_rpc(&database).await;
    let run = started(&rpc, "panics", Value::Null).await;
    assert_eq!(finished(&database.pool, run, SOON).await.status, "failed");
    rpc.call::<Value>(Request::RunsGet { id: run }).await;
    sqlx::query("UPDATE downbeat.run_history SET failed_because = 'melted' WHERE run_id = $1")
        .bind(run)
        .execute(&database.pool)
        .await
        .unwrap();
    // A newer scheduler may have written a word this one does not know: the run still reads.
    let view: Value = rpc.call(Request::RunsGet { id: run }).await;
    assert_eq!(view["failed_because"], "unknown");
}
