//! The control API, through the Rust client: every request is signed and checked, and every action
//! does what its preview says.

use crate::support;

use downbeat_client::types::{FailedBecause, QueuedBecause, RunStatus, RunsQuery, Started};
use std::time::Duration;

use chrono::NaiveDate;
use downbeat_client::types::{BackfillRequest, MarkSucceededRequest, OverrideChange, OverrideRequest, PauseRequest};
use downbeat_client::{Error, PauseTarget, PrivateKey, Scope};
use downbeat_e2e::*;
use serde_json::json;
use support::{Database, SOON, eventually, finished, with_api};

#[tokio::test]
async fn requests_without_a_valid_token_are_refused() {
    let database = Database::fresh().await;
    let (_app, client, listen) = support::with_api_at(&database).await;
    let base = format!("http://{listen}");

    let unsigned = reqwest::get(format!("{base}/v1/jobs")).await.unwrap();
    assert_eq!(unsigned.status(), 401);

    let stranger = downbeat_client::Client::builder(&base)
        .caller("local")
        .audience("local")
        .key(PrivateKey::generate())
        .connect()
        .await
        .unwrap();
    let refused = stranger.jobs().await.unwrap_err();
    assert!(matches!(refused, Error::Api { status: 401, .. }), "{refused}");

    let reader = client.acting_for("viewer", Scope::Read);
    let forbidden = reader.start("echo", &Text { text: "x".into() }).send().await.unwrap_err();
    assert!(matches!(forbidden, Error::Api { status: 403, .. }), "{forbidden}");

    let health = reqwest::get(format!("{base}/healthz")).await.unwrap();
    assert_eq!(health.status(), 200);
}

#[tokio::test]
async fn a_start_with_an_idempotency_key_creates_one_run() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let input = Text { text: "once".into() };
    let first = client.start("echo", &input).idempotency_key("order-7").send().await.unwrap();
    let again = client.start("echo", &input).idempotency_key("order-7").even_if_queued().send().await.unwrap();
    assert_eq!(again, Started::Repeated(first.run_id()));

    let wrong = client.start("echo", &json!({ "txt": "typo" })).send().await.unwrap_err();
    assert!(matches!(wrong, Error::Api { status: 422, .. }), "{wrong}");
}

#[tokio::test]
async fn runs_are_listed_with_their_reasons() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let started = client.start("panics", &()).send().await.unwrap();
    finished(&database.pool, started.run_id(), SOON).await;

    let failed = client.runs(&RunsQuery::new().status(RunStatus::Failed)).await.unwrap();
    assert_eq!(failed.items.len(), 1);
    assert_eq!(failed.items[0].failed_because, Some(FailedBecause::Panic));

    let run = client.run(started.run_id()).await.unwrap();
    assert!(run.reason.starts_with("Failed: the function panicked"), "{}", run.reason);
    assert_eq!(run.detail.unwrap().call_log.len(), 1);
}

#[tokio::test]
async fn a_running_job_can_be_cancelled() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let started = client.start("counts", &Seconds { seconds: 30 }).send().await.unwrap();
    eventually(
        &database.pool,
        &format!("SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{}' AND calls > 0)", started.run_id()),
        SOON,
    )
    .await;
    client.cancel_run(started.run_id()).send().await.unwrap();
    let done = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(done.status, "cancelled");
    assert_eq!(done.reason, "Cancelled by local.");
}

#[tokio::test]
async fn a_paused_job_holds_its_runs_until_resumed() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let admin = &client;
    let until = chrono::Utc::now() + chrono::TimeDelta::hours(1);
    admin
        .pause(&PauseTarget::Job("echo".into()), &PauseRequest::new("bad upstream data").until(until))
        .send()
        .await
        .unwrap();

    let started = client.start("echo", &Text { text: "held".into() }).send().await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let held = client.run(started.run_id()).await.unwrap();
    assert_eq!(held.queued_because, Some(QueuedBecause::Paused));
    assert!(held.reason.contains("bad upstream data"), "{}", held.reason);

    admin.resume(&PauseTarget::Job("echo".into())).send().await.unwrap();
    assert_eq!(finished(&database.pool, started.run_id(), SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_pause_needs_an_end_or_an_explicit_until_resumed() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let refused = client.pause(&PauseTarget::Job("echo".into()), &PauseRequest::new("why")).send().await.unwrap_err();
    assert!(matches!(refused, Error::Api { status: 400, .. }), "{refused}");
}

#[tokio::test]
async fn a_failed_step_can_be_retried_in_its_chain_or_marked_as_succeeded() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let admin = &client;

    let failed = client.start("panics", &()).send().await.unwrap();
    let failed_run = finished(&database.pool, failed.run_id(), SOON).await;
    let retried = admin.retry(failed.run_id()).send().await.unwrap();
    let retry = finished(&database.pool, retried, SOON).await;
    assert_eq!(retry.chain_id, failed_run.chain_id);

    let note = MarkSucceededRequest::new("fixed by hand");
    admin.mark_succeeded(failed.run_id(), &note).send().await.unwrap();
    let marked = client.run(failed.run_id()).await.unwrap();
    assert_eq!(marked.status, RunStatus::Succeeded);
    assert_eq!(marked.marked_by.as_deref(), Some("local"));
}

#[tokio::test]
async fn an_override_turns_a_day_off_and_the_calendar_shows_it() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let admin = &client;
    let day = NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();

    let normal = client.calendar(day).await.unwrap();
    assert_eq!(normal.entries.iter().filter(|entry| entry.schedule == "report").count(), 2);

    let request = OverrideRequest::new(["report"], day, OverrideChange::Off, "exchange holiday");
    let preview = admin.add_override(&request).preview().await.unwrap();
    assert_eq!(preview.effects, ["report on 2030-01-07: 0 occurrence(s) instead of 2."]);
    admin.add_override(&request).send().await.unwrap();

    let off = client.calendar(day).await.unwrap();
    assert!(off.entries.iter().all(|entry| entry.schedule != "report"));
    assert!(off.days_off.iter().any(|gap| gap.schedule == "report" && gap.reason.contains("exchange holiday")));
}

#[tokio::test]
async fn a_backfill_needs_a_dated_job() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let day = NaiveDate::from_ymd_opt(2030, 1, 7).unwrap();

    assert!(client.job("dated").await.unwrap().dated);
    assert!(!client.job("report").await.unwrap().dated);

    let unnamed = client.start_backfill(&BackfillRequest::new("report", day, day)).send().await.unwrap_err();
    assert!(
        matches!(&unnamed, Error::Api { status: 400, message, .. } if message.starts_with("report is not dated")),
        "{unnamed}"
    );
    let named =
        client.start_backfill(&BackfillRequest::new("dated", day, day).schedule("report")).send().await.unwrap_err();
    assert!(
        matches!(&named, Error::Api { status: 400, message, .. } if message == "report is not one of dated's schedules"),
        "{named}"
    );
    client.start_backfill(&BackfillRequest::new("dated", day, day)).send().await.unwrap();
}

#[tokio::test]
async fn a_backfill_runs_each_weekday_in_the_range_in_order() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    // 2030-01-04 is a Friday; the 5th and 6th are a weekend, which are not dates of the job.
    let request = BackfillRequest::new(
        "dated",
        NaiveDate::from_ymd_opt(2030, 1, 4).unwrap(),
        NaiveDate::from_ymd_opt(2030, 1, 7).unwrap(),
    );
    client.start_backfill(&request).send().await.unwrap();
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM downbeat.backfill WHERE state = 'done')",
        Duration::from_secs(30),
    )
    .await;
    let days: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT output FROM downbeat.run_history WHERE job_name = 'dated' ORDER BY finished_at")
            .fetch_all(&database.pool)
            .await
            .unwrap();
    assert_eq!(days, [json!("2030-01-04"), json!("2030-01-07")]);
}

#[tokio::test]
async fn a_chain_shows_every_job_it_could_reach() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let started = client.start("echo", &Text { text: "chain".into() }).send().await.unwrap();
    let first = finished(&database.pool, started.run_id(), SOON).await;
    support::finished_job(&database.pool, "both", SOON).await;
    let chain = client.chain(first.chain_id).await.unwrap();
    let jobs: Vec<&str> = chain.nodes.iter().map(|node| node.job.as_str()).collect();
    assert_eq!(jobs[0], "echo");
    for job in ["shout", "both", "after_change"] {
        assert!(jobs.contains(&job), "{jobs:?}");
    }
}

#[tokio::test]
async fn a_job_names_the_jobs_it_follows_in_the_order_written() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    assert_eq!(client.job("both").await.unwrap().parents, ["echo", "shout"]);
    assert!(client.job("echo").await.unwrap().parents.is_empty(), "echo follows no job");
    let jobs = client.jobs().await.unwrap();
    let listed = jobs.iter().find(|job| job.name == "shout").unwrap();
    assert_eq!(listed.parents, ["echo"], "the list shows them too");
}

/// A service, which may act only as itself.
async fn service(database: &Database) -> (support::App, downbeat_client::Client) {
    let key = PrivateKey::generate();
    let callers = format!(
        "audience = \"test\"\n[[caller]]\nname = \"billing\"\nkeys = [\"{}\"]\nmax_scope = \"administer\"\n",
        key.public().to_base64()
    );
    let (app, base) = support::with_callers(database, &callers).await;
    let client = downbeat_client::Client::builder(&base)
        .caller("billing")
        .audience("test")
        .key(key)
        .scope(Scope::Administer)
        .connect()
        .await
        .unwrap();
    (app, client)
}

#[tokio::test]
async fn a_service_may_only_act_as_itself() {
    let database = Database::fresh().await;
    let (_app, service) = service(&database).await;
    let impersonating = service.acting_for("alice", Scope::Operate);
    let refused = impersonating.start("echo", &Text { text: "x".into() }).send().await.unwrap_err();
    assert!(matches!(refused, Error::Api { status: 403, .. }), "{refused}");
    service.start("echo", &Text { text: "as myself".into() }).send().await.unwrap();
}

#[tokio::test]
async fn a_service_sees_every_chain_and_step_of_a_pipeline() {
    let database = Database::fresh().await;
    let (_app, service) = service(&database).await;
    let product = downbeat::InAppClient::connect(definition, &database.url).await.unwrap();
    let other = product.start(guarded, Number { n: 1 }).await.unwrap();
    finished(&database.pool, other.run_id(), SOON).await;
    let own = service.start("echo", &Text { text: "mine".into() }).send().await.unwrap();
    finished(&database.pool, own.run_id(), SOON).await;
    support::finished_job(&database.pool, "both", SOON).await;

    let basics = service.pipeline("basics").await.unwrap();
    let mut firsts: Vec<&str> = basics.recent_chains.iter().map(|chain| chain.first_job.as_str()).collect();
    firsts.sort_unstable();
    assert_eq!(firsts, ["echo", "guarded"]);
    let echo_chain = basics.recent_chains.iter().find(|chain| chain.first_job == "echo").unwrap();
    for step in ["echo", "shout", "both"] {
        assert!(echo_chain.statuses.contains_key(step), "{step}: {:?}", echo_chain.statuses);
    }

    let listed = service.pipelines().await.unwrap();
    let mut firsts: Vec<&str> =
        listed.iter().flat_map(|pipeline| &pipeline.recent_chains).map(|chain| chain.first_job.as_str()).collect();
    firsts.sort_unstable();
    assert_eq!(firsts, ["echo", "guarded"], "the list of pipelines shows the same chains");
}

#[tokio::test]
async fn concurrent_retries_with_one_idempotency_key_create_one_run() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let input = Text { text: "once".into() };
    let attempts = (0..8).map(|_| client.start("echo", &input).idempotency_key("payment-9").even_if_queued().send());
    let results = futures::future::join_all(attempts).await;
    let ids: std::collections::BTreeSet<_> = results.into_iter().map(|result| result.unwrap().run_id()).collect();
    assert_eq!(ids.len(), 1, "{ids:?}");
}

#[tokio::test]
async fn pausing_everything_holds_every_job_until_resumed() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    let admin = &client;
    admin.pause(&PauseTarget::All, &PauseRequest::new("database maintenance").until_resumed()).send().await.unwrap();

    let started = client.start("echo", &Text { text: "held".into() }).send().await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let held = client.run(started.run_id()).await.unwrap();
    assert_eq!(held.queued_because, Some(QueuedBecause::Paused));
    assert!(held.reason.contains("database maintenance"), "{}", held.reason);

    admin.resume(&PauseTarget::All).send().await.unwrap();
    assert_eq!(finished(&database.pool, started.run_id(), SOON).await.status, "succeeded");
}

#[tokio::test]
async fn a_service_starts_a_job_by_its_declared_name_and_input_type() {
    let database = Database::fresh().await;
    let (_app, client) = with_api(&database).await;
    // What a product's shared crate declares; its name must match the job's.
    downbeat_client::job_name!(echo: Text);
    let started = client.start_job(echo, &Text { text: "typed".into() }).send().await.unwrap();
    assert_eq!(finished(&database.pool, started.run_id(), SOON).await.status, "succeeded");
}
