//! Shutdown: SIGINT stops a process as SIGTERM does.

use crate::support;

use std::process::Command;
use std::time::Duration;

use downbeat::InAppClient;
use downbeat_e2e::*;
use sqlx::PgPool;
use support::rpc::{Rpc, local_rpc_in};
use support::{App, Database, SOON, eventually, finished_task};
use uuid::Uuid;

async fn wait_started(pool: &PgPool, run: Uuid, interruptions: i32) {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM downbeat.run WHERE run_id = '{run}' AND status = 'running'
           AND function_started_at IS NOT NULL AND interruptions = {interruptions})"
    );
    eventually(pool, &sql, SOON).await;
}

// SIGINT stops the process as SIGTERM does: the run goes back to the queue, the API stops
// answering and the server fires nothing more.
#[tokio::test]
async fn sigint_stops_the_worker_server_and_api_as_sigterm_does() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    // `schedules` turns on a schedule that fires every second.
    let Rpc { app, base, .. } = local_rpc_in(&database, ScheduleGroup::Ticker).await;
    finished_task(pool, "ticker", SOON).await;
    let run = client.start(counts, Seconds { seconds: 30 }).await.unwrap().run_id();
    wait_started(pool, run, 0).await;

    Command::new("kill").args(["-INT", &app.pid().to_string()]).status().unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while support::running(app.pid()) {
        assert!(tokio::time::Instant::now() < deadline, "the process did not stop on SIGINT");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let (state, because, interruptions): (String, Option<String>, i32) = sqlx::query_as(
        "SELECT status, queued_because, interruptions FROM downbeat.run WHERE finished_at IS NULL AND run_id = $1",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((state.as_str(), because.as_deref(), interruptions), ("queued", Some("no_free_worker"), 1));
    let workers: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.worker").fetch_one(pool).await.unwrap();
    assert_eq!(workers, 0);
    assert!(reqwest::get(format!("{base}/healthz")).await.is_err(), "the API stopped answering");
    let ticks = "SELECT count(*) FROM downbeat.run WHERE task_name = 'ticker'";
    let before: i64 = sqlx::query_scalar(ticks).fetch_one(pool).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let after: i64 = sqlx::query_scalar(ticks).fetch_one(pool).await.unwrap();
    assert_eq!(after, before, "nothing fired after the stop");
}

#[tokio::test]
async fn a_second_signal_during_drain_cuts_drain_short_and_stops_running_functions() {
    let database = Database::fresh().await;
    let pool = &database.pool;
    let client = InAppClient::connect(definition, &database.url).await.unwrap();
    let marker = std::env::temp_dir().join(format!("second-signal-{}", Uuid::new_v4()));
    // `DEFAULT_SETTINGS` uses `Settings::DEFAULT`, whose drain window is well over a few seconds;
    // a second signal during drain must cut that wait short and ask running functions to stop.
    let app = App::with_env(
        &database,
        &["worker"],
        ScheduleGroup::Base,
        &[(DEFAULT_SETTINGS, "1"), ("DOWNBEAT_QUEUES", "default=1")],
    );
    let run = client.start(stops_when_asked, Text { text: marker.display().to_string() }).await.unwrap().run_id();
    wait_started(pool, run, 0).await;

    let started = tokio::time::Instant::now();
    Command::new("kill").args(["-TERM", &app.pid().to_string()]).status().unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(support::running(app.pid()), "still draining after the first SIGTERM");
    assert!(!marker.exists(), "the running function has not been asked to stop during drain");
    Command::new("kill").args(["-INT", &app.pid().to_string()]).status().unwrap();

    // `stops_when_asked` returns `Ok(())` as soon as `asked_to_stop` fires, well before drain ends.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    while support::running(app.pid()) {
        assert!(tokio::time::Instant::now() < deadline, "second signal did not cut drain short");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(started.elapsed() < Duration::from_secs(6), "took {:?}", started.elapsed());
    let wrote = std::fs::read_to_string(&marker).unwrap_or_default();
    let _ = std::fs::remove_file(&marker);
    assert_eq!(wrote, "asked");

    let status: String = sqlx::query_scalar("SELECT status FROM downbeat.run WHERE run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(status, "succeeded");
    let workers: i64 = sqlx::query_scalar("SELECT count(*) FROM downbeat.worker").fetch_one(pool).await.unwrap();
    assert_eq!(workers, 0);
}
