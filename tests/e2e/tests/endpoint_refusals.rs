//! Requests an endpoint refuses: actions above the token's scope, starts it cannot accept, and a mark
//! as succeeded that does not apply.

use crate::support;

use downbeat_api::Scope;
use downbeat_client::types::StartResponse;
use serde_json::{Value, json};
use support::{Database, SOON, Signer, finished, with_api_at};

async fn status_of(signer: &Signer, path: &str, body: &Value) -> u16 {
    signer.send("POST", path, &serde_json::to_vec(body).unwrap()).await.status().as_u16()
}

#[tokio::test]
async fn an_operator_is_refused_every_administer_action() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let base = format!("http://{listen}");
    let admin = Signer::local(&base);
    let failed: StartResponse = admin.post("/v1/jobs/panics/runs", &json!({ "input": null })).await;
    assert_eq!(finished(&database.pool, failed.run_id, SOON).await.status, "failed");

    let operator = Signer { scope: Scope::Operate, ..Signer::local(&base) };
    let actions = [
        (
            "/v1/overrides".to_owned(),
            json!({ "schedules": ["report"], "date": "2030-01-07", "change": "off", "note": "holiday" }),
        ),
        ("/v1/backfills".to_owned(), json!({ "job": "dated", "from": "2030-01-04", "to": "2030-01-07" })),
        (format!("/v1/runs/{}/mark-succeeded", failed.run_id), json!({ "output": null, "note": "fixed by hand" })),
        ("/v1/jobs/echo/runs".to_owned(), json!({ "input": { "text": "x" }, "ignore_conditions": true })),
    ];
    for (path, body) in &actions {
        assert_eq!(status_of(&operator, path, body).await, 403, "POST {path} as an operator");
    }
    for (path, body) in &actions {
        assert!(
            status_of(&admin, &format!("{path}?preview=true"), body).await < 300,
            "the same request is fine for an administrator: {path}"
        );
    }
    let pause = serde_json::to_vec(&json!({ "note": "maintenance", "until_resumed": true })).unwrap();
    assert_eq!(operator.send("PUT", "/v1/pauses/job/echo", &pause).await.status(), 403, "a pause as an operator");
    let previewed = admin.send("PUT", "/v1/pauses/job/echo?preview=true", &pause).await;
    assert_eq!(previewed.status(), 200, "a pause is fine for an administrator");
}

#[tokio::test]
async fn a_dry_run_of_a_job_without_dry_run_support_or_a_start_of_an_unknown_job_is_refused() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let local = Signer::local(&format!("http://{listen}"));
    let dry = json!({ "input": { "text": "x" }, "dry_run": true });
    assert_eq!(status_of(&local, "/v1/jobs/echo/runs", &dry).await, 422);
    let plain = json!({ "input": { "text": "x" } });
    assert_eq!(status_of(&local, "/v1/jobs/no_such_job/runs", &plain).await, 404);
}

#[tokio::test]
async fn mark_as_succeeded_needs_a_failed_run_and_an_output_of_the_jobs_type() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let local = Signer::local(&format!("http://{listen}"));

    let succeeded: StartResponse = local.post("/v1/jobs/echo/runs", &json!({ "input": { "text": "fine" } })).await;
    assert_eq!(finished(&database.pool, succeeded.run_id, SOON).await.status, "succeeded");
    let note = json!({ "output": { "text": "fine" }, "note": "by hand" });
    let path = format!("/v1/runs/{}/mark-succeeded", succeeded.run_id);
    assert_eq!(status_of(&local, &path, &note).await, 409, "a run that did not fail");

    let plan = json!({ "input": { "code": 1, "output": "" } });
    let failed: StartResponse = local.post("/v1/jobs/exits/runs", &plan).await;
    assert_eq!(finished(&database.pool, failed.run_id, SOON).await.status, "failed");
    let path = format!("/v1/runs/{}/mark-succeeded", failed.run_id);
    let wrong = json!({ "output": 5, "note": "by hand" });
    assert_eq!(status_of(&local, &path, &wrong).await, 422, "an output that is not a Text");
    let still_failed: String = sqlx::query_scalar("SELECT status FROM downbeat.run_history WHERE run_id = $1")
        .bind(failed.run_id)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(still_failed, "failed");
}

// A list refuses a parameter it does not take, so a misspelt or retired one is never ignored.
#[tokio::test]
async fn the_audit_and_the_calendar_refuse_a_parameter_they_do_not_take() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let local = Signer::local(&format!("http://{listen}"));
    for path in ["/v1/audit?before=5", "/v1/calendar?data=2030-01-07"] {
        let answer = local.send("GET", path, b"").await;
        assert_eq!(answer.status(), 400, "GET {path}");
    }
    assert_eq!(local.send("GET", "/v1/calendar?date=2030-01-07", b"").await.status(), 200);
}

// A start names a date only for a dated job; an undated job's start refuses one rather than
// silently dropping it, through the job and through its schedule.
#[tokio::test]
async fn a_date_for_an_undated_job_is_refused() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let local = Signer::local(&format!("http://{listen}"));
    let dated = json!({ "input": { "text": "x" }, "for_date": "2030-01-07" });
    for path in ["/v1/jobs/echo/runs", "/v1/jobs/echo/runs?preview=true"] {
        let answer = local.send("POST", path, &serde_json::to_vec(&dated).unwrap()).await;
        assert_eq!(answer.status(), 400, "POST {path}");
        let error: Value = answer.json().await.unwrap();
        assert_eq!(error["error"], "bad_request");
        assert!(error["message"].as_str().unwrap().contains("for_date"), "{error}");
    }
    let schedule = json!({ "for_date": "2030-01-07" });
    assert_eq!(status_of(&local, "/v1/schedules/report/runs", &schedule).await, 400, "a schedule of an undated job");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(runs, 0, "nothing was started");
}

#[tokio::test]
async fn a_misspelt_preview_parameter_is_refused_instead_of_acting() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let admin = Signer::local(&format!("http://{listen}"));
    let pause = serde_json::to_vec(&json!({ "note": "maintenance", "until_resumed": true })).unwrap();
    let misspelt = admin.send("PUT", "/v1/pauses/job/echo?preveiw=true", &pause).await;
    assert_eq!(misspelt.status(), 400, "a misspelt preview must not pause for real");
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
    let (_app, _client, listen) = with_api_at(&database).await;
    let local = Signer::local(&format!("http://{listen}"));
    for parameter in [
        "status=faild",
        "status=unknown",
        "queued_because=no_worker",
        "skipped_because=nope",
        "failed_because=melted",
        "started_by=robot",
    ] {
        let answer = local.send("GET", &format!("/v1/runs?{parameter}"), b"").await;
        assert_eq!(answer.status(), 400, "GET /v1/runs?{parameter}");
        let error: Value = answer.json().await.unwrap();
        assert_eq!(error["error"], "bad_request", "{parameter}");
    }
    let answer = local.send("GET", "/v1/runs?status=faild", b"").await;
    let error: Value = answer.json().await.unwrap();
    assert!(error["message"].as_str().unwrap().contains("`succeeded`"), "names the words it takes: {error}");
    assert_eq!(local.send("GET", "/v1/runs?status=failed&started_by=person", b"").await.status(), 200);
}

// A stored word the engine does not know is an error, not a run shown with an "unknown" reason.
#[tokio::test]
async fn a_stored_word_outside_its_set_reads_as_unknown() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let local = Signer::local(&format!("http://{listen}"));
    let started: StartResponse = local.post("/v1/jobs/panics/runs", &json!({ "input": null })).await;
    assert_eq!(finished(&database.pool, started.run_id, SOON).await.status, "failed");
    let path = format!("/v1/runs/{}", started.run_id);
    assert_eq!(local.send("GET", &path, b"").await.status(), 200);
    sqlx::query("UPDATE downbeat.run_history SET failed_because = 'melted' WHERE run_id = $1")
        .bind(started.run_id)
        .execute(&database.pool)
        .await
        .unwrap();
    // A newer scheduler may have written a word this one does not know: the run still reads.
    let answer = local.send("GET", &path, b"").await;
    assert_eq!(answer.status(), 200, "GET {path}");
    let view: Value = answer.json().await.unwrap();
    assert_eq!(view["failed_because"], "unknown");
}
