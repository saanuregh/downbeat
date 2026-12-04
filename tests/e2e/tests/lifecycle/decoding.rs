//! Strict decoding of every kind of request, the checkpoint limit, and a stored input with extra
//! fields still read.

use crate::support;

use std::process::{Command, Stdio};

use downbeat::InAppClient;
use downbeat_e2e::runtime_jobs::*;
use downbeat_e2e::*;
use support::{App, Database, SOON, finished};
use uuid::Uuid;

/// Puts a queued run of a job straight into the table, with this stored input.
async fn insert_queued(database: &Database, job: &str, input: serde_json::Value) -> Uuid {
    let run_id = Uuid::new_v4();
    let chain_id = Uuid::new_v4();
    sqlx::query("INSERT INTO downbeat.chain (chain_id, pipeline, first_job) VALUES ($1, 'runtime_rules', $2)")
        .bind(chain_id)
        .bind(job)
        .execute(&database.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO downbeat.run (run_id, job_name, queue, priority, due_at, started_by, chain_id, input, input_hash, turn_key)
         VALUES ($1, $2, 'default', 0, now(), 'client', $3, $4, md5($1::text), $2 || ':' || md5($1::text))",
    )
    .bind(run_id)
    .bind(job)
    .bind(chain_id)
    .bind(input)
    .execute(&database.pool)
    .await
    .unwrap();
    run_id
}

fn lopsided() -> Wrapped {
    Wrapped { inner: Lopsided { kept: "a".into(), written_only: "b".into() } }
}

#[tokio::test]
async fn a_checkpoint_over_64_kib_is_refused() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(checkpoints_too_much, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let answers = done.output.unwrap()["text"].as_str().unwrap().to_owned();
    let (later, now) = answers.split_once('\n').unwrap();
    assert!(later.contains("the limit is 65536"), "checkpoint: {later}");
    assert!(now.contains("the limit is 65536"), "checkpoint_now: {now}");
}

#[tokio::test]
async fn in_app_client_decodes_strictly_and_names_the_unknown_field() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();

    let refused = client.start(takes_lopsided, lopsided()).await.unwrap_err().to_string();
    assert!(refused.contains("inner.written_only"), "{refused}");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.run").fetch_one(&database.pool).await.unwrap();
    assert_eq!(runs, 0, "nothing was created");
}

#[tokio::test]
async fn run_start_from_a_job_decodes_strictly_and_names_the_unknown_field() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let _app = App::start(&database);

    let run = client.start(starts_lopsided, ()).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    let answer = done.output.unwrap()["text"].as_str().unwrap().to_owned();
    assert!(answer.contains("inner.written_only"), "{answer}");
    let started: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM downbeat.run WHERE job_name = 'takes_lopsided')
              + (SELECT count(*) FROM downbeat.run_history WHERE job_name = 'takes_lopsided')",
    )
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(started, 0, "no run of takes_lopsided was created");
}

#[test]
fn run_once_decodes_strictly_and_names_the_unknown_field() {
    let output = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(["run-once", "takes_lopsided", "--input", r#"{"inner":{"kept":"a","written_only":"b"}}"#])
        .env("DOWNBEAT_ENVIRONMENT", "test")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let printed = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success(), "run-once accepted an unknown field: {printed}");
    assert!(printed.contains("inner.written_only"), "{printed}");

    let accepted = Command::new(env!("CARGO_BIN_EXE_e2e-app"))
        .args(["run-once", "takes_lopsided", "--input", r#"{"inner":{"kept":"a"}}"#])
        .env("DOWNBEAT_ENVIRONMENT", "test")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(accepted.status.success(), "{}", String::from_utf8_lossy(&accepted.stderr));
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
