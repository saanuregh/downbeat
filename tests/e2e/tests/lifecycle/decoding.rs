//! Strict decoding of every kind of request, the checkpoint limit, and a stored input with extra
//! fields still read.

use crate::support;

use downbeat::InAppClient;
use downbeat_e2e::runtime_tasks::*;
use downbeat_e2e::*;
use support::{App, Database, SOON, finished, insert_queued, started_app};

fn lopsided() -> Wrapped {
    Wrapped { inner: Lopsided { kept: "a".into(), written_only: "b".into() } }
}

#[tokio::test]
async fn a_checkpoint_over_64_kib_is_refused() {
    let (database, client, _app) = started_app().await;

    let run = client.start(checkpoints_too_much, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let answer = done.output.unwrap()["text"].as_str().unwrap().to_owned();
    assert!(answer.contains("the limit is 65536"), "{answer}");
}

#[tokio::test]
async fn in_app_client_decodes_strictly_and_names_the_unknown_field() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let refused = client.start(takes_lopsided, lopsided()).await.unwrap_err().to_string();
    assert!(refused.contains("inner.written_only"), "{refused}");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NULL")
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "nothing was created");
}

#[test]
fn run_once_decodes_strictly_and_names_the_unknown_field() {
    let (ok, printed) =
        support::e2e_app(&["run-once", "takes_lopsided", "--input", r#"{"inner":{"kept":"a","written_only":"b"}}"#]);
    assert!(!ok, "run-once accepted an unknown field: {printed}");
    assert!(printed.contains("inner.written_only"), "{printed}");

    let (ok, printed) = support::e2e_app(&["run-once", "takes_lopsided", "--input", r#"{"inner":{"kept":"a"}}"#]);
    assert!(ok, "{printed}");
}

#[tokio::test]
async fn a_stored_input_with_extra_fields_is_still_read() {
    let database = Database::fresh().await;
    let stored = serde_json::json!({ "inner": { "kept": "read", "written_only": "b", "unknown": 1 }, "more": true });
    let run = insert_queued(&database, "takes_lopsided", stored).await;
    let _app = App::start(&database);

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.output.unwrap()["text"], "read");
}
