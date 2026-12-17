//! Stopping a run: a cancel asks the function first, and a shutdown during preparing counts nothing.

use crate::support;

use std::time::Duration;

use downbeat::InAppClient;
use downbeat::rpc::Request;
use downbeat::rpc::types::Done;
use downbeat_e2e::runtime_tasks::checkpoints_marks_then_waits;
use downbeat_e2e::*;
use support::rpc::{input, local_rpc};
use support::{App, Database, SOON, eventually, finished, started_app, until_run};
use uuid::Uuid;

#[tokio::test]
async fn a_cancel_asks_the_function_to_stop_before_killing_it() {
    let database = Database::fresh().await;
    let rpc = local_rpc(&database).await;
    let marker = std::env::temp_dir().join(format!("asked-{}", Uuid::new_v4()));

    let started = rpc.start_task_with("stops_when_asked", input(&Text { text: marker.display().to_string() })).await;
    until_run(&database.pool, started.run_id(), "calls > 0").await;
    rpc.call::<Done>(Request::RunsCancel { id: started.run_id(), preview: false }).await;

    let done = finished(&database.pool, started.run_id(), SOON).await;
    let asked = marker.exists();
    let _ = std::fs::remove_file(&marker);
    assert_eq!(done.status, "cancelled", "{}", done.reason);
    assert!(asked, "the function was asked to stop and had time to answer");
}

#[tokio::test]
async fn a_run_being_prepared_at_shutdown_goes_back_to_the_queue_uncounted() {
    let (database, client, app) = started_app().await;

    let run = client.start(slow_to_prepare, Text { text: "slowly".into() }).await.unwrap().run_id();
    until_run(&database.pool, run, "status = 'running'").await;
    // Its condition takes five seconds, so the run is still being prepared when the stop comes.
    tokio::time::sleep(Duration::from_secs(1)).await;
    app.stop();

    let (state, because, due_now, calls, failures, interruptions): (String, Option<String>, bool, i32, i32, i32) =
        sqlx::query_as(
            "SELECT status, queued_because, run_at <= now(), calls, failures, interruptions
               FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1",
        )
        .bind(run)
        .fetch_one(&database.pool)
        .await
        .unwrap();
    assert_eq!(state, "queued", "the run went back to the queue");
    assert_eq!(because.as_deref(), Some("no_free_worker"), "it was stopped while being prepared");
    assert!(due_now, "the next worker may take it at once");
    assert_eq!((calls, failures, interruptions), (0, 0, 0), "nothing was counted");
}

// The run had no checkpoint when it was claimed; it stores one, then is interrupted.
#[tokio::test]
async fn a_run_interrupted_after_storing_its_first_checkpoint_says_it_continues_from_it() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let app = App::logging_with_env(
        &database,
        &["server", "worker"],
        ScheduleGroup::Base,
        &[("DOWNBEAT_QUEUES", "default=2")],
    );
    let marker = app.finished_dir.join("checkpointed");

    let run =
        client.start(checkpoints_marks_then_waits, Text { text: marker.display().to_string() }).await.unwrap().run_id();
    let deadline = tokio::time::Instant::now() + SOON;
    while !marker.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the task never returned from its checkpoint; the app logged:\n{}",
            app.log()
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Drain (1 s), then the stop is asked and ignored, then time_to_stop (1 s): the run sleeps on.
    let log = app.stop_and_read_log();

    let reason: Option<String> =
        sqlx::query_scalar("SELECT reason FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1")
            .bind(run)
            .fetch_one(&database.pool)
            .await
            .unwrap();
    let reason = reason.unwrap_or_default();
    assert!(reason.contains("continuing from its checkpoint"), "{reason}; the app logged:\n{log}");
}

#[tokio::test]
async fn a_run_claimed_as_the_worker_stops_goes_back_to_the_queue_uncounted() {
    let database = Database::fresh().await;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    database.hold("echo").await;
    let run = client.start(echo, Text { text: "claimed too late".into() }).await.unwrap().run_id();
    let app = App::with_env(&database, &["worker"], ScheduleGroup::Base, &[("DOWNBEAT_QUEUES", "default=1")]);
    eventually(&database.pool, "SELECT EXISTS (SELECT 1 FROM downbeat.worker)", SOON).await;

    // The slot's next claim waits for the table inside its statement, and finds the run once the
    // pause is gone, after the worker was told to stop.
    let mut blocker = database.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE downbeat.run IN ACCESS EXCLUSIVE MODE").execute(&mut *blocker).await.unwrap();
    sqlx::query("DELETE FROM downbeat.pause").execute(&mut *blocker).await.unwrap();
    eventually(
        &database.pool,
        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database()
                         AND wait_event_type = 'Lock' AND query LIKE '%SET status = ''running''%')",
        SOON,
    )
    .await;
    std::process::Command::new("kill").args(["-TERM", &app.pid().to_string()]).status().unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    blocker.commit().await.unwrap();
    app.stop();

    let unfinished: Option<(String, Option<String>, i32, i32, i32)> = sqlx::query_as(
        "SELECT status, queued_because, calls, failures, interruptions FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1",
    )
    .bind(run)
    .fetch_optional(&database.pool)
    .await
    .unwrap();
    let (state, because, calls, failures, interruptions) =
        unfinished.expect("the run was not called after the worker began to stop");
    assert_eq!((state.as_str(), because.as_deref()), ("queued", Some("no_free_worker")), "the run went back");
    assert_eq!((calls, failures, interruptions), (0, 0, 0), "nothing was counted");
}
