//! Warnings: a run that warns still succeeds, keeps its warnings, starts its children and needs
//! attention; a retried call starts without the failed call's warnings; a run marked as succeeded
//! by a person needs no attention for them.

use crate::support;

use std::path::Path;

use downbeat::Event;
use downbeat_client::types::{MarkSucceededRequest, RunStatus, RunView};
use downbeat_e2e::Text;
use support::{SOON, delivered, finished, finished_job, with_api};

/// Waits until `on_event` has delivered this finished run, and returns the view it was given.
async fn delivered_view(path: &Path) -> RunView {
    serde_json::from_str(&delivered(path, SOON).await).unwrap()
}

#[tokio::test]
async fn a_run_that_warns_succeeds_starts_its_children_and_needs_attention() {
    let database = support::Database::fresh().await;
    let (app, client) = with_api(&database).await;

    let run = client.start("warns", &Text { text: "a,b".into() }).send().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    let view = client.run(run).await.unwrap();
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.warnings, ["a skipped", "b skipped"]);
    assert_eq!(view.reason, "Succeeded with 2 warnings; the first: a skipped.");
    finished_job(&database.pool, "after_warns", SOON).await;

    let delivered = delivered_view(&app.finished_dir.join(format!("{run}.json"))).await;
    assert_eq!(delivered.warnings, view.warnings);
    let event = Event::Finished(delivered);
    assert!(event.needs_attention());
    assert_eq!(event.summary(), format!("warns run {}: {}", &run.simple().to_string()[24..], view.reason));

    let quiet = client.start("echo", &Text { text: "no warnings".into() }).send().await.unwrap().run_id();
    finished(&database.pool, quiet, SOON).await;
    let quiet = client.run(quiet).await.unwrap();
    assert!(quiet.warnings.is_empty());
    assert_eq!(quiet.reason, "Succeeded.");
    let stored: Option<Vec<String>> = sqlx::query_scalar("SELECT warnings FROM downbeat.run_history WHERE run_id = $1")
        .bind(quiet.run_id)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(stored, None, "a run without warnings stores none");
    app.stop();
}

#[tokio::test]
async fn a_retried_call_starts_without_the_failed_calls_warnings() {
    let database = support::Database::fresh().await;
    let (app, client) = with_api(&database).await;
    let marker = app.finished_dir.join("called once");

    let input = Text { text: marker.display().to_string() };
    let run = client.start("warns_then_recovers", &input).send().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    let view = client.run(run).await.unwrap();
    assert_eq!((view.status, view.calls), (RunStatus::Succeeded, 2));
    assert!(view.warnings.is_empty(), "{:?}", view.warnings);
    assert_eq!(view.reason, "Succeeded.");
    app.stop();
}

#[tokio::test]
async fn a_failed_run_keeps_its_warnings_and_marking_it_needs_no_attention() {
    let database = support::Database::fresh().await;
    let (app, client) = with_api(&database).await;

    let run = client.start("warns_then_fails", &()).send().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    let view = client.run(run).await.unwrap();
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.warnings, ["fell back to the last good copy"]);
    assert!(Event::Finished(delivered_view(&app.finished_dir.join(format!("{run}.json"))).await).needs_attention());

    client.mark_succeeded(run, &MarkSucceededRequest::new("fixed by hand")).send().await.unwrap();
    let marked = delivered_view(&app.finished_dir.join(format!("{run}:marked.json"))).await;
    assert_eq!(marked.status, RunStatus::Succeeded);
    assert_eq!(marked.warnings, ["fell back to the last good copy"], "marking keeps what the call recorded");
    assert!(!Event::Finished(marked).needs_attention(), "a person already looked at it");
    app.stop();
}

#[tokio::test]
async fn a_call_that_times_out_keeps_no_warnings_even_when_it_returns_in_its_grace() {
    let database = support::Database::fresh().await;
    let (app, client) = with_api(&database).await;
    let run = client.start("warns_then_times_out", &()).send().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    let view = client.run(run).await.unwrap();
    assert_eq!(view.status, RunStatus::Failed);
    assert!(view.warnings.is_empty(), "{:?}", view.warnings);
    app.stop();
}

#[tokio::test]
async fn a_warning_with_a_nul_character_is_stored() {
    let database = support::Database::fresh().await;
    let (app, client) = with_api(&database).await;
    let run = client.start("warns_with_a_nul", &()).send().await.unwrap().run_id();
    finished(&database.pool, run, SOON).await;
    let view = client.run(run).await.unwrap();
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.warnings, ["row a\u{fffd}b skipped"]);
    app.stop();
}
