//! The control API's limits on who may ask for what: body size, a caller's highest scope, the rate
//! limit, and that scope alone decides what a token sees and does.

use crate::support;

use downbeat_api::{PrivateKey, Scope};
use downbeat_client::types::{
    ApiError, AuditEntry, BackfillRequest, BackfillView, CalendarDay, ChainView, OverrideChange, OverrideRequest,
    OverrideView, Page, PauseRequest, QueueView, RunView, StartRequest, StartResponse,
};
use downbeat_client::types::{BackfillState, ErrorCode, Started};
use serde_json::json;
use support::{Database, Signer, with_api_at, with_callers};

/// A callers file with one caller of this name and `max_scope`, and its key.
fn caller(name: &str, max_scope: &str) -> (String, PrivateKey) {
    let key = PrivateKey::generate();
    let entry = format!(
        "[[caller]]\nname = \"{name}\"\nkeys = [\"{}\"]\nmax_scope = \"{max_scope}\"\n",
        key.public().to_base64()
    );
    (entry, key)
}

/// The test product trusting one caller, `operator`, who may be granted anything, and a signer for
/// it with each scope.
async fn operator(database: &Database) -> (support::App, [Signer; 3]) {
    let (entry, key) = caller("operator", "administer");
    let (app, base) = with_callers(database, &format!("audience = \"test\"\n{entry}")).await;
    let signer = |scope| Signer {
        base: base.clone(),
        caller: "operator".into(),
        audience: "test".into(),
        key: key.clone(),
        scope,
    };
    (app, [signer(Scope::Read), signer(Scope::Operate), signer(Scope::Administer)])
}

#[tokio::test]
async fn a_body_over_256_kib_is_too_large() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let body = serde_json::to_vec(&json!({ "input": { "text": "x".repeat(300 * 1024) } })).unwrap();

    let response = Signer::local(&format!("http://{listen}")).send("POST", "/v1/jobs/echo/runs", &body).await;
    assert_eq!(response.status(), 413);
    let error: ApiError = response.json().await.unwrap();
    assert_eq!(error.error, ErrorCode::TooLarge);
}

#[tokio::test]
async fn a_token_asking_for_more_than_its_callers_highest_scope_is_forbidden() {
    let database = Database::fresh().await;
    let (entry, key) = caller("dashboard", "read");
    let (_app, base) = with_callers(&database, &format!("audience = \"test\"\n{entry}")).await;
    let mut dashboard = Signer { base, caller: "dashboard".into(), audience: "test".into(), key, scope: Scope::Read };

    assert_eq!(dashboard.send("GET", "/v1/jobs", b"").await.status(), 200);
    dashboard.scope = Scope::Operate;
    assert_eq!(dashboard.send("GET", "/v1/jobs", b"").await.status(), 403);
}

#[tokio::test]
async fn a_caller_over_its_burst_is_rate_limited() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let local = Signer::local(&format!("http://{listen}"));

    let requests = (0..150).map(|_| local.send("GET", "/v1/jobs", b""));
    let statuses: Vec<u16> =
        futures::future::join_all(requests).await.iter().map(|response| response.status().as_u16()).collect();
    let limited = statuses.iter().filter(|status| **status == 429).count();
    let answered = statuses.iter().filter(|status| **status == 200).count();
    assert_eq!(limited + answered, 150, "{statuses:?}");
    assert!(answered >= 100, "the burst of 100 is answered: {answered}");
    assert!(limited > 0, "some of 150 requests at once are refused");
}

#[tokio::test]
async fn refused_requests_are_reported_at_most_once_a_minute() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    // A token that does not verify names no caller the scheduler can trust, so none is reported.
    let impostor = Signer { key: PrivateKey::generate(), ..Signer::local(&format!("http://{listen}")) };
    for _ in 0..3 {
        assert_eq!(impostor.send("GET", "/v1/jobs", b"").await.status(), 401);
    }
    support::eventually(
        &database.pool,
        "SELECT count(*) = 1 FROM downbeat.audit
          WHERE action = 'event' AND detail->>'event' = 'request_refused'
            AND detail->>'caller' IS NULL AND (detail->>'status')::int = 401",
        support::SOON,
    )
    .await;
}

#[tokio::test]
async fn a_used_changing_token_is_kept_until_six_seconds_after_it_expires() {
    let database = Database::fresh().await;
    let (_app, _client, listen) = with_api_at(&database).await;
    let local = Signer::local(&format!("http://{listen}"));
    let body = serde_json::to_vec(&json!({ "input": { "text": "once" } })).unwrap();
    let binding = downbeat_api::RequestBinding { method: "POST", path_and_query: "/v1/jobs/echo/runs", body: &body };
    let claims = downbeat_api::Claims::for_request(
        &local.caller,
        &local.caller,
        &local.audience,
        local.scope,
        binding,
        chrono::Utc::now().timestamp(),
    );
    let token = downbeat_api::sign(&local.key, &claims);
    let response = local.send_with("POST", "/v1/jobs/echo/runs", &body, &token).await;
    assert!(response.status().is_success(), "{}", response.status());

    let expires_at: i64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM expires_at)::bigint FROM downbeat.used_token WHERE caller = $1 AND jti = $2",
    )
    .bind(&claims.iss)
    .bind(&claims.jti)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!((expires_at - (claims.exp + 6)).abs() <= 1, "expires_at {expires_at}, exp {}", claims.exp);
}

// Rule 14.16: an Idempotency-Key belongs to one caller, actor and job.
#[tokio::test]
async fn an_idempotency_key_is_scoped_to_its_caller_actor_and_job() {
    let database = Database::fresh().await;
    database.hold("echo").await;
    database.hold("shout").await;
    let (console_entry, console_key) = caller("console", "operate");
    let (portal_entry, portal_key) = caller("portal", "operate");
    let people = "acts_for_people = true\n";
    let callers = format!("audience = \"test\"\n{console_entry}{people}{portal_entry}{people}");
    let (_app, base) = with_callers(&database, &callers).await;
    let client =
        |name: &str, key| downbeat_client::Client::builder(&base).caller(name).audience("test").key(key).connect();
    let console = client("console", console_key).await.unwrap();
    let portal = client("portal", portal_key).await.unwrap();
    let start = |client: &downbeat_client::Client, actor: &'static str, job: &'static str| {
        let client = client.clone();
        async move {
            let person = client.acting_for(actor, Scope::Operate);
            person.start(job, &json!({ "text": "x" })).idempotency_key("shared").even_if_queued().send().await.unwrap()
        }
    };

    let first = start(&console, "alice", "echo").await;
    let other_actor = start(&console, "bob", "echo").await;
    let other_job = start(&console, "alice", "shout").await;
    let other_caller = start(&portal, "alice", "echo").await;
    for started in [first, other_actor, other_job, other_caller] {
        assert!(!matches!(started, Started::Repeated(_)), "{started:?}");
    }
    assert_ne!(first.run_id(), other_actor.run_id(), "another actor's key starts its own run");
    assert_ne!(first.run_id(), other_job.run_id(), "the same key for another job starts its own run");
    assert_ne!(first.run_id(), other_caller.run_id(), "the same actor name under another caller starts its own run");

    let again = start(&console, "alice", "echo").await;
    assert_eq!(again, Started::Repeated(first.run_id()));
}

#[tokio::test]
async fn running_a_schedule_now_needs_operate_and_administer_to_ignore_conditions() {
    let database = Database::fresh().await;
    let (_app, [reader, operator, _]) = operator(&database).await;
    let path = "/v1/schedules/report/runs";

    assert_eq!(reader.send("POST", path, b"{}").await.status(), 403, "read does not start");
    let ignoring = serde_json::to_vec(&json!({ "ignore_conditions": true })).unwrap();
    assert_eq!(operator.send("POST", path, &ignoring).await.status(), 403, "operate does not ignore conditions");
    assert_eq!(operator.send("POST", path, b"{}").await.status(), 201);
}

#[tokio::test]
async fn a_read_token_sees_every_job() {
    let database = Database::fresh().await;
    let (_app, [reader, _, admin]) = operator(&database).await;
    let pause = serde_json::to_value(PauseRequest::new("hold").until_resumed()).unwrap();
    for job in ["echo", "panics", "dated"] {
        let _: serde_json::Value = admin.put(&format!("/v1/pauses/job/{job}"), &pause).await;
    }
    let echo = serde_json::to_value(StartRequest::new(json!({ "text": "mine" })));
    let _: StartResponse = admin.post("/v1/jobs/echo/runs", &echo.unwrap()).await;
    let other: StartResponse = admin.post("/v1/jobs/panics/runs", &json!({})).await;
    let day = chrono::NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
    let off = OverrideRequest::new(["report"], day, OverrideChange::Off, "holiday");
    let _: serde_json::Value = admin.post("/v1/overrides", &serde_json::to_value(off).unwrap()).await;
    let backfill = BackfillRequest::new("dated", day, day);
    let _: serde_json::Value = admin.post("/v1/backfills", &serde_json::to_value(backfill).unwrap()).await;
    support::eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE job_name = 'dated')",
        support::SOON,
    )
    .await;

    let run: RunView = reader.get(&format!("/v1/runs/{}", other.run_id)).await;
    assert_eq!(run.job, "panics");
    let runs: Page<RunView> = reader.get("/v1/runs").await;
    let mut jobs: Vec<&str> = runs.items.iter().map(|run| run.job.as_str()).collect();
    jobs.sort_unstable();
    assert_eq!(jobs, ["dated", "echo", "panics"]);
    let audit: Page<AuditEntry> = reader.get("/v1/audit").await;
    for job in ["echo", "panics", "dated"] {
        assert!(audit.items.iter().any(|entry| entry.job.as_deref() == Some(job)), "{job}: {:?}", audit.items);
    }
    assert!(audit.items.iter().any(|entry| entry.schedule.as_deref() == Some("report")), "{:?}", audit.items);
    let queues: Vec<QueueView> = reader.get("/v1/queues").await;
    assert_eq!(queues.iter().map(|queue| queue.queued).sum::<i64>(), 3, "{queues:?}");
    assert_eq!(reader.get::<Page<OverrideView>>("/v1/overrides").await.items.len(), 1);
    assert_eq!(reader.get::<Page<BackfillView>>("/v1/backfills").await.items.len(), 1);
    let calendar: CalendarDay = reader.get("/v1/calendar?date=2030-01-08").await;
    assert!(calendar.entries.iter().any(|entry| entry.job == "report"), "{calendar:?}");
}

#[tokio::test]
async fn cancelling_a_chain_that_reaches_other_jobs_needs_only_operate() {
    let database = Database::fresh().await;
    let (_app, [reader, operator, admin]) = operator(&database).await;
    let pause = serde_json::to_value(PauseRequest::new("hold").until_resumed()).unwrap();
    let _: serde_json::Value = admin.put("/v1/pauses/job/shout", &pause).await;

    let start = json!({ "input": { "text": "mine" } });
    let echo: StartResponse = operator.post("/v1/jobs/echo/runs", &start).await;
    support::eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE job_name = 'shout')",
        support::SOON,
    )
    .await;
    let run: RunView = reader.get(&format!("/v1/runs/{}", echo.run_id)).await;
    let path = format!("/v1/chains/{}/cancel", run.chain_id);

    assert_eq!(reader.send("POST", &path, b"").await.status(), 403, "read does not cancel");
    let still: ChainView = reader.get(&format!("/v1/chains/{}", run.chain_id)).await;
    assert_eq!(still.cancelled_at, None);
    assert_eq!(operator.send("POST", &path, b"").await.status(), 200, "the chain holds echo and shout");
    let cancelled: ChainView = reader.get(&format!("/v1/chains/{}", run.chain_id)).await;
    assert!(cancelled.cancelled_at.is_some());
}

#[tokio::test]
async fn cancelling_a_backfill_whose_chain_reaches_other_jobs_needs_only_administer() {
    let database = Database::fresh().await;
    let (_app, [_, operator, admin]) = operator(&database).await;
    // The backfill's date runs `dated`, then `files_dated`, which is held.
    let pause = serde_json::to_value(PauseRequest::new("hold").until_resumed()).unwrap();
    let _: serde_json::Value = admin.put("/v1/pauses/job/files_dated", &pause).await;
    let day = chrono::NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();
    let backfill = BackfillRequest::new("dated", day, day);
    let _: serde_json::Value = admin.post("/v1/backfills", &serde_json::to_value(backfill).unwrap()).await;
    support::eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE job_name = 'files_dated')",
        support::SOON,
    )
    .await;
    let id = admin.get::<Page<BackfillView>>("/v1/backfills").await.items[0].backfill_id;
    let path = format!("/v1/backfills/{id}/cancel");

    assert_eq!(operator.send("POST", &path, b"").await.status(), 403, "operate does not cancel a backfill");
    let still = admin.get::<Page<BackfillView>>("/v1/backfills").await.items;
    assert_eq!(still[0].state, BackfillState::Running, "a refused cancel changes nothing");
    assert_eq!(admin.send("POST", &path, b"").await.status(), 200);
    let cancelled = admin.get::<Page<BackfillView>>("/v1/backfills").await.items;
    assert_eq!(cancelled[0].state, BackfillState::Cancelled);
}
