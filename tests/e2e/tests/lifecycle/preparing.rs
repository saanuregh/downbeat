//! Preparing a run: bounded by its timeout, and fenced.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use serde_json::json;
use support::rpc::{fresh_local_rpc, input};
use support::{App, Database, SOON, finished, insert_queued, insert_queued_with_timeout, started_app, until_run};
use uuid::Uuid;

#[tokio::test]
async fn a_timeout_while_a_run_is_prepared_gets_another_attempt() {
    let (database, client, _app) = started_app().await;
    let marker = std::env::temp_dir().join(format!("prepared-{}", Uuid::new_v4()));

    let run = client.start(times_out_while_prepared, Text { text: marker.display().to_string() }).await.unwrap();
    let done = finished(&database.pool, run.run_id(), SOON).await;
    let _ = std::fs::remove_file(&marker);
    assert_eq!(done.status, "succeeded", "{}", done.reason);
    assert_eq!(done.failures, 1, "the timeout counted as a failed attempt");
}

#[tokio::test]
async fn preparing_is_bounded_by_the_timeout_a_person_set() {
    let (database, rpc) = fresh_local_rpc().await;

    // Its condition takes five seconds, well within the task's own timeout.
    let request = input(json!({ "text": "in a hurry" })).timeout(Duration::from_secs(1));
    let started = rpc.start_task_with("slow_to_prepare", request).await;
    let done = finished(&database.pool, started.run_id(), SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("timeout"), "{}", done.reason);
    assert!(done.reason.contains("preparing"), "{}", done.reason);
    assert_eq!(done.calls, 0, "the function was never called");
}

#[tokio::test]
async fn nothing_is_written_for_a_run_whose_fence_was_raised_while_it_was_prepared() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let run = client.start(slow_to_prepare, Text { text: "fenced".into() }).await.unwrap().run_id();
    let _app = App::start(&database);
    until_run(&database.pool, run, "status = 'running'").await;

    // Marked, so a prepared write would show; the reaper leaves the run alone for 14 s.
    sqlx::query(
        "UPDATE downbeat.run SET fence = fence + 1, input_hash = 'untouched', turn_key = 'untouched' WHERE run_id = $1",
    )
    .bind(run)
    .execute(&database.pool)
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_secs(7)).await;

    let (input_hash, turn_key, calls): (Option<String>, Option<String>, i32) = sqlx::query_as(
        "SELECT input_hash, turn_key, calls FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1",
    )
    .bind(run)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert_eq!(input_hash.as_deref(), Some("untouched"));
    assert_eq!(turn_key.as_deref(), Some("untouched"));
    assert_eq!(calls, 0, "the function was not started");
    let ended: i64 =
        sqlx::query_scalar("SELECT count(*) FROM downbeat.run WHERE finished_at IS NOT NULL AND run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    assert_eq!(ended, 0, "the run was not ended");
}

// One runtime thread, so a rule that ran on it would stop the heartbeats of every run on the worker.
#[tokio::test]
async fn a_slow_dates_rule_obeys_the_timeout_and_a_cancel_and_holds_up_no_other_run() {
    let database = Database::fresh().await;
    let env = [("DOWNBEAT_QUEUES", "default=3"), ("TOKIO_WORKER_THREADS", "1")];
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &env);
    let healthy = insert_queued(&database, "holds", json!({ "seconds": 300, "n": 0 })).await;
    until_run(&database.pool, healthy, "function_started_at IS NOT NULL").await;
    std::fs::write(app.finished_dir.join("slow_rule"), "").unwrap();

    // Without a timeout, only the cancel can end it.
    let cancelled = insert_queued_with_timeout(&database, "has_a_slow_date", json!(null), Some("0")).await;
    until_run(&database.pool, cancelled, "status = 'running'").await;
    let cancel = "UPDATE downbeat.run SET cancel_requested_by = 'someone' WHERE run_id = $1";
    sqlx::query(cancel).bind(cancelled).execute(&database.pool).await.unwrap();
    assert_eq!(finished(&database.pool, cancelled, SOON).await.status, "cancelled");

    let timed_out = insert_queued(&database, "has_a_slow_date", json!(null)).await;
    let done = finished(&database.pool, timed_out, SOON).await;
    assert_eq!(done.failed_because.as_deref(), Some("timeout"), "{}", done.reason);

    let kept: bool = sqlx::query_scalar(
        "SELECT status = 'running' AND calls = 1 AND lease_expires_at > now() FROM downbeat.run WHERE run_id = $1",
    )
    .bind(healthy)
    .fetch_one(&database.pool)
    .await
    .unwrap();
    assert!(kept, "the other run kept its lease");
}

#[tokio::test]
async fn a_slow_answer_of_the_database_does_not_use_up_the_runs_timeout() {
    let database = Database::fresh().await;
    let app = App::with(&database, &["worker"], ScheduleGroup::Base);
    let rule = app.finished_dir.join("slow_rule");
    std::fs::write(&rule, "").unwrap();
    let run = insert_queued_with_timeout(&database, "has_a_slow_date", json!(null), Some("1.2 seconds")).await;
    until_run(&database.pool, run, "status = 'running'").await;

    // The rule now answers, and what the conditions then ask waits past the run's timeout, but not so long
    // that the run's lease lapses and another try of it hides what this one did.
    let mut slow = database.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE downbeat.run IN ACCESS EXCLUSIVE MODE").execute(&mut *slow).await.unwrap();
    std::fs::remove_file(&rule).unwrap();
    tokio::time::sleep(Duration::from_millis(1600)).await;
    slow.rollback().await.unwrap();

    let done = finished(&database.pool, run, SOON).await;
    assert_eq!((done.status.as_str(), done.failures), ("succeeded", 0), "{}", done.reason);
    let fence: i64 = sqlx::query_scalar("SELECT fence::int8 FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(fence, 2, "claimed once and ended");
}

// The function has ended, so nothing but these limits can end the wait for `ready_by`.
#[tokio::test]
async fn a_ready_by_that_does_not_answer_obeys_the_timeout_and_a_stop() {
    let database = Database::fresh().await;
    let app = App::with(&database, &["worker"], ScheduleGroup::Base);
    std::fs::write(app.finished_dir.join("slow_rule"), "").unwrap();
    let not_ready = async |timeout: &str| {
        insert_queued_with_timeout(&database, "waits_for_the_next_time", json!(null), Some(timeout)).await
    };
    let timed_out = finished(&database.pool, not_ready("2 seconds").await, SOON).await;
    assert_eq!(timed_out.status, "failed");
    assert!(timed_out.reason.contains("its ready_by function took longer"), "{}", timed_out.reason);

    let waiting = not_ready("0").await;
    until_run(&database.pool, waiting, "function_started_at IS NOT NULL").await;
    let began = std::time::Instant::now();
    app.stop();
    assert!(began.elapsed() < Duration::from_secs(12), "stopped after {:?}", began.elapsed());
    until_run(&database.pool, waiting, "status = 'queued' AND interruptions = 1 AND failures = 0").await;
}
