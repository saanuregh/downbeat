//! Callback delivery with a callback that is slow or refuses, and with rows too old to deliver.

use crate::support;

use std::path::Path;
use std::time::Duration;

use downbeat::InAppClient;
use downbeat_client::types::MarkSucceededRequest;
use downbeat_e2e::*;
use support::{App, Database, SOON, eventually, finished, with_api};

/// Waits until `on_event` has written this file, and returns what it holds.
async fn delivered(path: &Path, within: Duration) -> String {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            return text;
        }
        assert!(tokio::time::Instant::now() < deadline, "{} was not delivered within {within:?}", path.display());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn a_delivery_names_the_environment_the_scheduler_runs_in() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    let run = client.start(echo, Text { text: "where".into() }).await.unwrap().run_id();
    let environment = delivered(&app.finished_dir.join(format!("{run}.environment")), SOON).await;
    app.stop();
    assert_eq!(environment, "test");
}

#[tokio::test]
async fn a_row_is_pushed_five_minutes_ahead_while_its_callback_runs() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    std::fs::write(app.finished_dir.join("slow"), "").unwrap();

    let run = client.start(echo, Text { text: "slow".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    eventually(
        &database.pool,
        &format!(
            "SELECT deliver_after > now() + interval '4 minutes' FROM downbeat.run_delivery WHERE run_id = '{run}'"
        ),
        SOON,
    )
    .await;
    let delivered = app.finished_dir.join(run.to_string());
    assert!(!delivered.exists(), "the callback was still running when the row was pushed ahead");

    eventually(
        &database.pool,
        &format!("SELECT NOT EXISTS (SELECT 1 FROM downbeat.run_delivery WHERE run_id = '{run}')"),
        SOON,
    )
    .await;
    assert_eq!(std::fs::read_to_string(&delivered).unwrap(), "succeeded");
}

#[tokio::test]
async fn a_refused_delivery_comes_round_again_after_five_minutes() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    std::fs::write(app.finished_dir.join("refuse"), "").unwrap();

    let run = client.start(echo, Text { text: "refused".into() }).await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    eventually(
        &database.pool,
        &format!(
            "SELECT deliver_after BETWEEN now() + interval '4 minutes' AND now() + interval '6 minutes'
             FROM downbeat.run_delivery WHERE run_id = '{run}'"
        ),
        SOON,
    )
    .await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let still_ahead: bool = sqlx::query_scalar(
        "SELECT deliver_after BETWEEN now() + interval '4 minutes' AND now() + interval '6 minutes'
         FROM downbeat.run_delivery WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(still_ahead, "the refused row stays pending, five minutes ahead");
    assert!(!app.finished_dir.join(run.to_string()).exists(), "nothing was delivered");
}

#[tokio::test]
async fn an_event_recorded_more_than_a_day_ago_is_dropped_without_a_call() {
    let database = Database::fresh().await;
    let app = App::start(&database);
    let event: i64 = sqlx::query_scalar(
        "WITH a AS (INSERT INTO downbeat.audit (at, actor, action, detail)
         VALUES (now() - interval '2 days', 'test', 'event',
                 '{\"event\": \"database_unreachable\", \"worker\": \"w\"}') RETURNING audit_id),
         d AS (INSERT INTO downbeat.event_delivery (audit_id) SELECT audit_id FROM a)
         SELECT audit_id FROM a",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();

    eventually(
        &database.pool,
        &format!("SELECT NOT EXISTS (SELECT 1 FROM downbeat.event_delivery WHERE audit_id = {event})"),
        SOON,
    )
    .await;
    assert!(!app.finished_dir.join(format!("event-{event}")).exists(), "the old event was not delivered");
}

#[tokio::test]
async fn a_hung_on_event_is_given_up_after_ten_seconds_and_later_rows_still_arrive() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);
    let hang_file = app.finished_dir.join("hang");
    std::fs::write(&hang_file, "").unwrap();

    let hung = client.start(echo, Text { text: "hung".into() }).await.unwrap().run_id();
    finished(&database.pool, hung, SOON).await;
    // Only once the call is inside its wait may `hang` go: a call that starts later would not hang.
    delivered(&app.finished_dir.join(format!("hanging-{hung}")), SOON).await;
    std::fs::remove_file(&hang_file).unwrap();

    let later = client.start(echo, Text { text: "later".into() }).await.unwrap().run_id();
    finished(&database.pool, later, SOON).await;
    let text = delivered(&app.finished_dir.join(later.to_string()), SOON).await;
    assert_eq!(text, "succeeded");
    assert!(!app.finished_dir.join(hung.to_string()).exists(), "the hung call was given up");
    let still_ahead: bool = sqlx::query_scalar(
        "SELECT deliver_after > now() + interval '4 minutes' FROM downbeat.run_delivery WHERE run_id = $1",
    )
    .bind(hung)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(still_ahead, "the hung row waits five minutes for its next try");
}

#[tokio::test]
async fn a_dry_run_is_delivered_as_a_dry_run() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::start(&database);

    let run = client.start(rehearses, Text { text: "rehearsal".into() }).dry_run().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    let json = delivered(&app.finished_dir.join(format!("{run}.json")), SOON).await;
    let view: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(view["dry_run"], true, "{view}");
    assert_eq!(view["pipeline"], "basics", "{view}");
    assert_eq!(view["input"], serde_json::json!({ "text": "rehearsal" }), "{view}");
}

#[tokio::test]
async fn marking_as_succeeded_delivers_again_under_its_own_id() {
    let database = Database::fresh().await;
    let (app, client) = with_api(&database).await;

    let run = client.start("panics", &()).send().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    assert_eq!(delivered(&app.finished_dir.join(run.to_string()), SOON).await, "failed");

    client.mark_succeeded(run, &MarkSucceededRequest::new("fixed by hand")).send().await.unwrap();
    let marked = delivered(&app.finished_dir.join(format!("{run}:marked")), SOON).await;
    assert_eq!(marked, "succeeded");
    assert_eq!(std::fs::read_to_string(app.finished_dir.join(run.to_string())).unwrap(), "failed");
}

#[tokio::test]
async fn a_run_marked_while_its_first_delivery_runs_is_still_delivered_as_marked() {
    let database = Database::fresh().await;
    let (app, client) = with_api(&database).await;
    // Each finished-run delivery waits three seconds first: time to mark the run meanwhile.
    std::fs::write(app.finished_dir.join("slow"), "").unwrap();

    let run = client.start("panics", &()).send().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    eventually(
        &database.pool,
        &format!(
            "SELECT deliver_after > now() + interval '4 minutes' FROM downbeat.run_delivery WHERE run_id = '{run}'"
        ),
        SOON,
    )
    .await;
    client.mark_succeeded(run, &MarkSucceededRequest::new("fixed by hand")).send().await.unwrap();

    assert_eq!(delivered(&app.finished_dir.join(run.to_string()), SOON).await, "failed");
    let marked = delivered(&app.finished_dir.join(format!("{run}:marked")), SOON).await;
    assert_eq!(marked, "succeeded");
}
